//! The fixes of the template injection findings (the fixes of template_injection.go): an expansion in a `run:`
//! script of bash or sh becomes a variable of the shell, which is set in the `env:` of the step.

use std::collections::{HashMap, HashSet};
use std::sync::LazyLock;

use jactionlint_config::Config;
use jactionlint_core::gofmt::go_to_lower;
use jactionlint_core::{Error, Fix, NoFix, NoFixCode, TextEdit};
use jactionlint_fix::render_yaml_value;
use jactionlint_workflow::ast::{Env, EnvVar, ExecRun, Job, Step, Str, go_space};
use regex::Regex;

use super::context::{TiContext, env_name_for, posix_shell, simple_ref_text, ti_enabled};
use super::shell_scan::{ShPlace, ShQuote, ShSpan, analyze_shell_placeholders};
use crate::support::exprs::{ExprSpan, scan_exprs};
use crate::support::refs::RefSet;
use crate::support::source::SourceIndex;
use crate::support::walk::walk_step_strings;

static ENV_NAME_RE: LazyLock<Regex> = LazyLock::new(|| Regex::new(r"^[A-Za-z_][A-Za-z0-9_]*$").unwrap());

/// `tiFixPlan`: the result of [`plan_template_injection_fixes`]. Both maps are by the byte offset of the `${{` in the
/// value of the string.
#[derive(Debug, Default)]
pub struct TiFixPlan {
    /// The fixes of the expansions which can be fixed. The expansions which are fixed together have the same fix.
    pub fixes: HashMap<usize, Fix>,
    /// Why an expansion is left alone although the rule fixes expansions in general.
    pub no_fix: HashMap<usize, NoFix>,
}

impl TiFixPlan {
    /// `apply`: sets the fix, or else the reason why there is none, on the finding of the expansion.
    pub fn apply(&self, e: &mut Error, start: usize) {
        if let Some(f) = self.fixes.get(&start) {
            e.fix = Some(f.clone());
        } else if let Some(n) = self.no_fix.get(&start) {
            e.no_fix = Some(n.clone());
        }
    }

    /// `why`: the reason for an expansion of a script that the rule fixes in general but not here. The first reason
    /// stays: it is the one that stopped the expansion.
    fn why(&mut self, start: usize, code: NoFixCode, reason: &str) {
        self.no_fix.entry(start).or_insert_with(|| no_fix(code, reason));
    }
}

fn no_fix(code: NoFixCode, reason: &str) -> NoFix {
    NoFix { code, reason: reason.to_string(), option: String::new() }
}

/// `tiFixInput`: what is needed to fix the expansions in one script.
pub struct TiFixInput<'a> {
    pub idx: &'a SourceIndex,
    pub ctx: &'a TiContext<'a>,
    pub cfg: Option<&'a Config>,
    pub s: &'a Str,
    /// The step when the string is its `run:` script. Nothing is fixed for the other strings.
    pub run: Option<&'a ExecRun>,
}

struct Candidate<'s> {
    span: &'s ExprSpan,
    place: &'s ShPlace,
    path: Vec<String>,
    text: String,
    src_off: usize,
}

/// `planTemplateInjectionFixes`: the fix for each expansion of the script by the byte offset of its `${{` in the value
/// of the string. All the expansions which can be fixed together get the same fix: it replaces them with shell
/// variables and defines the variables in the `env:` of the step, so that applying one of the fixes does all of them.
/// Expansions which cannot be fixed are missing.
///
/// Fixes which are not provably equivalent (the value is not in quotes, so quoting it changes word splitting) are
/// separate and marked unsafe. Only `run:` scripts for bash and sh are fixed.
pub fn plan_template_injection_fixes(input: &TiFixInput<'_>) -> TiFixPlan {
    let mut plan = TiFixPlan::default();
    let Some(run) = input.run else { return plan };
    let (idx, ctx, s) = (input.idx, input.ctx, input.s);
    let Some(step) = ctx.step else { return plan };
    if let Err(reason) = posix_shell(ctx.wf, ctx.job, run) {
        for sp in scan_exprs(s) {
            plan.why(
                sp.start,
                NoFixCode::UnsupportedShape,
                &format!("{reason}. read the value from an environment variable by hand"),
            );
        }
        return plan;
    }
    let spans = scan_exprs(s);
    if spans.is_empty() {
        return plan;
    }
    let sh_spans: Vec<ShSpan> = spans.iter().map(|sp| ShSpan { start: sp.start, end: sp.end }).collect();
    let places = analyze_shell_placeholders(&s.value, &sh_spans);

    let mut cands = Vec::new();
    for (sp, place) in spans.iter().zip(&places) {
        if place.cannot {
            if !place.split.is_empty() {
                plan.no_fix.insert(sp.start, no_fix(NoFixCode::NeedsJudgment, place.split));
            } else {
                plan.why(sp.start, NoFixCode::UnsupportedShape, "the fix cannot tell where the expression sits in the script (a construct the scanner does not follow, or a script that does not parse). read the value from an environment variable by hand");
            }
            continue;
        }
        if !ti_enabled(input.cfg, ctx.classify(sp).tier) {
            continue;
        }
        let Some((path, text)) = simple_ref_text(sp) else {
            plan.why(sp.start, NoFixCode::UnsupportedShape, "the expression is not a plain reference to a property of a context (it calls a function or combines values), so the fix does not move it. pass it in the env: of the step by hand");
            continue;
        };
        let off = idx.value_offset(s, sp.start).filter(|&off| idx.matches(off, sp.text(s)));
        let Some(off) = off else {
            plan.why(
                sp.start,
                NoFixCode::UnsupportedShape,
                "the position of the expression in the file is not exact (an escape or a folded line), so the fix does not edit it",
            );
            continue;
        };
        cands.push(Candidate { span: sp, place, path, text, src_off: off });
    }
    if cands.is_empty() {
        return plan;
    }

    // A variable which the script may assign is not read in place of an expression: it may hold another value by then.
    // A new variable takes none of the names in the script. v2 looks at the env: blocks only.
    let names = script_names(&s.value, &spans);
    let mut taken: HashSet<String> = names.words.clone();
    for e in [step.env.as_ref(), ctx.job.and_then(|j| j.env.as_ref()), ctx.wf.and_then(|w| w.env.as_ref())] {
        for v in e.and_then(|e| e.vars.as_ref()).into_iter().flat_map(|v| v.values()) {
            taken.insert(go_to_lower(&v.name.value));
        }
    }
    // A new variable of the step also changes what the env context holds in the step: it takes none of the names
    // that an expression of the step reads through it (`env.NAME`, `env['NAME']`), and none is made when an expression
    // reads the context as a whole or by a computed name, or an env: of the job or the workflow gets its variables
    // from an expression, which may define any name. Not in v2.
    let (env_reads, env_read_any) = step_env_reads(step);
    taken.extend(env_reads);
    let no_new_var = if env_read_any {
        Some(
            "an expression of the step reads the env context as a whole or by a computed name, which a new variable of the step would change. pass the value in the env: of the step by hand",
        )
    } else if env_levels(ctx)[1..].iter().flatten().any(|e| e.dynamic()) {
        Some(
            "an env: of the job or the workflow gets its variables from an expression, which may define the variable the fix would add to the step and hide from it. pass the value in the env: of the step by hand, under a name you know is free",
        )
    } else {
        None
    };

    for unsafe_ in [false, true] {
        let mut edits = Vec::new();
        let mut starts = Vec::new();
        let mut defined: HashMap<String, String> = HashMap::new(); // lower case expression text -> variable name
        let mut new_var: HashMap<String, String> = HashMap::new(); // name -> line "NAME: ${{ expr }}" of a new one
        let mut new_order: Vec<String> = Vec::new(); // the names of new_var in the order they were made
        let mut used_new: HashSet<String> = HashSet::new(); // the new variables an edit reads: the others are not added
        for c in &cands {
            if c.place.unsafe_.is_empty() == unsafe_ {
                continue;
            }
            let default =
                default_env_var(ctx.job, &c.path.join(".")).filter(|v| !names.written.contains(&go_to_lower(v)));
            let name = if let Some(v) = default {
                // The runner sets the variable for every step.
                v.to_string()
            } else if c.path[0] == "env" && c.path.len() == 2 && !names.written.contains(&go_to_lower(&c.path[1])) {
                // The variable exists already: the shell can read it directly.
                // The expression is not case-sensitive, the shell is: the variable is the key as it is written in the
                // env: which wins, and a fix which cannot be exact (another level spells it differently) is not made.
                // An env: written as an expression or with inserted keys may define it in any spelling, at the level
                // that wins or beside it. Not in v2, which reads the spelling of the plain keys only.
                if env_levels(ctx).into_iter().flatten().any(Env::dynamic) {
                    plan.why(c.span.start, NoFixCode::NeedsJudgment, "an env: of the step, the job or the workflow gets its variables from an expression, which may spell the variable of the env context differently, and the shell reads only the exact name. read the value into a variable whose name you know by hand");
                    continue;
                }
                let name = env_key_spelling(ctx, &c.path[1]);
                if name.is_empty() || !ENV_NAME_RE.is_match(&name) {
                    plan.why(c.span.start, NoFixCode::UnsupportedShape, "the variable of the env context is spelled differently at another level or is not a name the shell can read, so the fix cannot name it exactly");
                    continue;
                }
                name
            } else if c.path[0] == "env" && step_env_may_set(step.env.as_ref(), &c.path) {
                // A value of the step's env: cannot read the other variables of that env:, so the expression moved
                // there reads the variable of the job or the workflow, not the one of the step that the script sees.
                // Not in v2, which reads the variable of the shell even when the script assigns it.
                plan.why(c.span.start, NoFixCode::NeedsJudgment, "the script assigns the variable of the env context that the expression reads, and the env: of the step sets it, where a new variable could not read it. read the value into a variable of another name at the start of the script by hand");
                continue;
            } else {
                let key = go_to_lower(&c.text);
                match defined.get(&key) {
                    Some(n) => n.clone(),
                    None => {
                        let mut name = reuse_env_name(step.env.as_ref(), &key);
                        if names.written.contains(&go_to_lower(&name)) {
                            name.clear();
                        }
                        if name.is_empty() {
                            if let Some(reason) = no_new_var {
                                plan.why(c.span.start, NoFixCode::NeedsJudgment, reason);
                                continue;
                            }
                            name = unique_env_name(&env_name_for(&c.path), &mut taken);
                            new_var.insert(
                                name.clone(),
                                format!("{name}: {}", render_yaml_value(&format!("${{{{ {} }}}}", c.text))),
                            );
                            new_order.push(name.clone());
                        }
                        defined.insert(key, name.clone());
                        name
                    }
                }
            };
            let mut repl = shell_replacement(c.place.quote, &name);
            let (mut start, mut end) = (c.src_off, c.src_off + (c.span.end - c.span.start));
            let v = s.value.as_bytes();
            if c.place.quote == ShQuote::Single
                && !s.quoted
                && c.span.start > 0
                && c.span.end < v.len()
                && start > 0
                && v[c.span.start - 1] == b'\''
                && v[c.span.end] == b'\''
                && idx.matches(start - 1, "'")
                && idx.matches(end, "'")
            {
                // '${{ x }}' is the whole single quoted word: replace the quotes too
                repl = format!("\"${{{name}}}\"");
                start -= 1;
                end += 1;
            }
            // The text goes into a YAML scalar: escape it for the way the scalar is written
            let Some(repl) = idx.sites().at(start).and_then(|site| site.insert(&repl)) else {
                plan.why(c.span.start, NoFixCode::UnsupportedShape, "the script is written in a way that cannot hold the text of the fix (escapes or a flow collection), so the fix does not edit it");
                continue;
            };
            edits.push(TextEdit { start, end, new_text: repl });
            starts.push(c.span.start);
            used_new.insert(name);
        }
        if edits.is_empty() {
            continue;
        }
        let new_vars: Vec<&str> =
            new_order.iter().filter(|n| used_new.contains(*n)).map(|n| new_var[n].as_str()).collect();
        if !new_vars.is_empty() {
            let Some(ins) = env_insertion(input, step.env.as_ref(), &new_vars) else {
                for &st in &starts {
                    plan.why(st, NoFixCode::UnsupportedShape, "the step is not written in a way the fix can add an env: to (variables from an expression, or an unusual layout). pass the value in the env: of the step by hand");
                }
                continue;
            };
            edits.push(ins);
        }
        // An edit inside a node which an alias repeats (the env: or the script of this step, the step, or its job
        // with an anchor that an alias names) would change the other places too, which the check of the fix does not
        // see: the alias itself does not change. Not in v2.
        if edits.iter().any(|e| idx.sites().shared(e.start)) {
            for &st in &starts {
                plan.why(st, NoFixCode::UnsupportedShape, "the step shares its script or its env: with another place of the workflow through a YAML anchor and alias, and the fix would change that place too. pass the value in the env: of the step by hand");
            }
            continue;
        }
        let description = if starts.len() > 1 {
            format!("Pass {} expressions through environment variables", starts.len())
        } else {
            "Pass the expression through an environment variable".to_string()
        };
        let f = Fix { description, unsafe_, edits };
        for s in starts {
            plan.fixes.insert(s, f.clone());
        }
    }
    plan
}

/// The `env:` of the step sets, or may set, a variable that the reference to the env context (`env` or `env.NAME`)
/// reads. The values of an `env:` read the env context of the level above it, without the variables of that `env:`.
fn step_env_may_set(env: Option<&Env>, path: &[String]) -> bool {
    let Some(env) = env else { return false };
    if env.dynamic() {
        return true;
    }
    let vars = env.vars.as_ref();
    match path.get(1) {
        Some(name) => vars.is_some_and(|v| v.contains_key(&go_to_lower(name))),
        None => vars.is_some_and(|v| !v.is_empty()),
    }
}

/// The names of the variables that the expressions of the step read through the env context, in lower case, and
/// whether one of them reads the context as a whole or by a name it computes (`toJSON(env)`, `env[matrix.name]`).
fn step_env_reads(step: &Step) -> (HashSet<String>, bool) {
    let mut rs = RefSet::default();
    walk_step_strings(step, &mut |s| rs.add_string(s));
    rs.add_condition(step.if_.as_ref());
    let mut names = HashSet::new();
    let mut any = false;
    for r in rs.refs.iter().filter(|r| r.chain.first().is_some_and(|c| c == "env")) {
        match r.chain.get(1) {
            Some(n) if n != "*" => {
                names.insert(n.clone());
            }
            _ => any = true,
        }
    }
    (names, any)
}

/// The `env:` of the step, of its job and of the workflow, from the level that wins to the one that loses.
fn env_levels<'a>(ctx: &TiContext<'a>) -> [Option<&'a Env>; 3] {
    [ctx.step.and_then(|s| s.env.as_ref()), ctx.job.and_then(|j| j.env.as_ref()), ctx.wf.and_then(|w| w.env.as_ref())]
}

/// `envKeySpelling`: the key of the env: entry which defines the variable for the step, spelled as it is written, or
/// "" when no entry defines it or the levels spell it differently (the shell variable is then not known for sure).
fn env_key_spelling(ctx: &TiContext<'_>, name: &str) -> String {
    let name = go_to_lower(name);
    let mut spelling = String::new();
    for e in env_levels(ctx) {
        let Some(v) = e.and_then(|e| e.vars.as_ref()).and_then(|v| v.get(&name)) else { continue };
        if spelling.is_empty() {
            spelling = v.name.value.clone();
        } else if spelling != v.name.value {
            return String::new();
        }
    }
    spelling
}

/// `defaultEnvVars`: the properties of the github and runner contexts and the environment variables which the runner
/// sets to the same values for every step.
/// https://docs.github.com/en/actions/reference/workflows-and-actions/variables#default-environment-variables
const DEFAULT_ENV_VARS: &[(&str, &str)] = &[
    ("github.actor", "GITHUB_ACTOR"),
    ("github.actor_id", "GITHUB_ACTOR_ID"),
    ("github.api_url", "GITHUB_API_URL"),
    ("github.base_ref", "GITHUB_BASE_REF"),
    ("github.event_name", "GITHUB_EVENT_NAME"),
    ("github.graphql_url", "GITHUB_GRAPHQL_URL"),
    ("github.head_ref", "GITHUB_HEAD_REF"),
    ("github.job", "GITHUB_JOB"),
    ("github.ref", "GITHUB_REF"),
    ("github.ref_name", "GITHUB_REF_NAME"),
    ("github.ref_protected", "GITHUB_REF_PROTECTED"),
    ("github.ref_type", "GITHUB_REF_TYPE"),
    ("github.repository", "GITHUB_REPOSITORY"),
    ("github.repository_id", "GITHUB_REPOSITORY_ID"),
    ("github.repository_owner", "GITHUB_REPOSITORY_OWNER"),
    ("github.repository_owner_id", "GITHUB_REPOSITORY_OWNER_ID"),
    ("github.run_attempt", "GITHUB_RUN_ATTEMPT"),
    ("github.run_id", "GITHUB_RUN_ID"),
    ("github.run_number", "GITHUB_RUN_NUMBER"),
    ("github.server_url", "GITHUB_SERVER_URL"),
    ("github.sha", "GITHUB_SHA"),
    ("github.triggering_actor", "GITHUB_TRIGGERING_ACTOR"),
    ("github.workflow", "GITHUB_WORKFLOW"),
    ("github.workflow_ref", "GITHUB_WORKFLOW_REF"),
    ("github.workflow_sha", "GITHUB_WORKFLOW_SHA"),
    ("runner.arch", "RUNNER_ARCH"),
    ("runner.name", "RUNNER_NAME"),
    ("runner.os", "RUNNER_OS"),
    ("runner.debug", "RUNNER_DEBUG"),
    ("runner.environment", "RUNNER_ENVIRONMENT"),
];

/// `containerEnvVars`: the same, but in a job that runs in a container the context has the path on the host and the
/// variable has the path in the container.
const CONTAINER_ENV_VARS: &[(&str, &str)] = &[
    ("github.workspace", "GITHUB_WORKSPACE"),
    ("runner.temp", "RUNNER_TEMP"),
    ("runner.tool_cache", "RUNNER_TOOL_CACHE"),
];

/// `defaultEnvVar`.
fn default_env_var(job: Option<&Job>, path: &str) -> Option<&'static str> {
    let find = |t: &[(&str, &'static str)]| t.iter().find(|(p, _)| *p == path).map(|(_, v)| *v);
    if let Some(v) = find(DEFAULT_ENV_VARS) {
        return Some(v);
    }
    // v2 looks for the container of the job only when there is a job
    find(CONTAINER_ENV_VARS).filter(|_| job.is_some_and(|j| j.container.is_none()))
}

/// `reuseEnvName`: a variable of the env: of the step which is already set from the expression.
fn reuse_env_name(env: Option<&Env>, lower_text: &str) -> String {
    let vars = env.and_then(|e| e.vars.as_ref());
    for v in vars.into_iter().flat_map(|v| v.values()) {
        if is_set_from(v, lower_text) && ENV_NAME_RE.is_match(&v.name.value) {
            return v.name.value.clone();
        }
    }
    String::new()
}

fn is_set_from(v: &EnvVar, lower_text: &str) -> bool {
    let t = go_to_lower(v.value.value.trim_matches(go_space));
    t.len() >= 5 && t.starts_with("${{") && t.ends_with("}}") && t[3..t.len() - 2].trim_matches(go_space) == lower_text
}

/// The names in a script outside of its expressions, in lower case.
#[derive(Debug, Default, PartialEq)]
struct ScriptNames {
    /// Every word which could be the name of a variable.
    words: HashSet<String>,
    /// The words which the script may assign: a word followed by `=`, `+=`, `[` or `:=` (`A=1`, `${A:=1}`), and a
    /// word which is not read with `$` (`read A`, `for A in`, `export A`, `printf -v A`, `(( A++ ))`). It errs on the
    /// side of a name being assigned: a word of a command or of a comment counts too.
    written: HashSet<String>,
}

fn script_names(script: &str, spans: &[ExprSpan]) -> ScriptNames {
    let mut b = script.as_bytes().to_vec();
    for sp in spans {
        let end = sp.end.min(b.len());
        b[sp.start.min(end)..end].fill(b' ');
    }
    let ident = |c: u8| c.is_ascii_alphanumeric() || c == b'_';
    let mut names = ScriptNames::default();
    let mut i = 0;
    while i < b.len() {
        if !(b[i].is_ascii_alphabetic() || b[i] == b'_') || (i > 0 && ident(b[i - 1])) {
            i += 1;
            continue;
        }
        let mut j = i;
        while j < b.len() && ident(b[j]) {
            j += 1;
        }
        let word = go_to_lower(&String::from_utf8_lossy(&b[i..j]));
        let (before, after) = (&b[..i], &b[j..]);
        let read =
            before.ends_with(b"$") || before.ends_with(b"${") || before.ends_with(b"${#") || before.ends_with(b"${!");
        let assigned = [&b"="[..], b"+=", b"[", b":="].iter().any(|p| after.starts_with(p));
        if !read || assigned {
            names.written.insert(word.clone());
        }
        names.words.insert(word);
        i = j;
    }
    names
}

/// `uniqueEnvName`.
fn unique_env_name(base: &str, taken: &mut HashSet<String>) -> String {
    let mut name = base.to_string();
    let mut i = 2;
    while taken.contains(&go_to_lower(&name)) {
        name = format!("{base}_{i}");
        i += 1;
    }
    taken.insert(go_to_lower(&name));
    name
}

/// `shellReplacement`: the text which replaces a placeholder so that the shell expands the variable.
fn shell_replacement(q: ShQuote, name: &str) -> String {
    match q {
        ShQuote::Double => format!("${{{name}}}"),
        ShQuote::Unquoted => format!("\"${{{name}}}\""),
        ShQuote::Single => format!("'\"${{{name}}}\"'"),
    }
}

/// `envInsertion`: the edit which adds the variables to the env: of the step, or creates the env: after the `run:`
/// script. The lines are "NAME: value".
fn env_insertion(input: &TiFixInput<'_>, env: Option<&Env>, vars: &[&str]) -> Option<TextEdit> {
    let idx = input.idx;
    let nl = if idx.crlf { "\r\n" } else { "\n" };
    if let Some(env) = env {
        let Some(all) = env.vars.as_ref().filter(|v| !env.dynamic() && !v.is_empty()) else {
            return None; // variables which come from an expression may be the ones the fix adds
        };
        let mut first: Option<&EnvVar> = None;
        for v in all.values() {
            if first.is_none_or(|f| v.name.pos.is_before(&f.name.pos)) {
                first = Some(v);
            }
        }
        let first = first?;
        let key = idx.offset(first.name.pos.line, first.name.pos.col)?;
        let ls = idx.line_start(first.name.pos.line);
        let prefix = std::str::from_utf8(&idx.src[ls..key]).ok()?;
        if !prefix.trim_start_matches(' ').is_empty() {
            return None;
        }
        let text: String = vars.iter().map(|v| format!("{prefix}{v}{nl}")).collect();
        return Some(TextEdit { start: ls, end: ls, new_text: text });
    }

    // Insert a new env: after the lines of the run: key.
    let kp = input.run?.run_pos?;
    let key = idx.offset(kp.line, kp.col)?;
    if !idx.matches(key, "run:") {
        return None;
    }
    let ls = idx.line_start(kp.line);
    let prefix = &idx.src[ls..key];
    let t: &[u8] = {
        let n = prefix.iter().take_while(|&&b| b == b' ').count();
        &prefix[n..]
    };
    if !t.is_empty() && t != b"- " {
        return None; // a flow mapping or something else we do not edit
    }
    if prefix.len() != kp.col - 1 {
        return None;
    }
    let indent = " ".repeat(kp.col - 1);
    let mut last = kp.line;
    for l in kp.line + 1..=idx.line_starts.len() {
        let line = &idx.src[idx.line_start(l)..idx.line_end(l)];
        let lead = line.iter().take_while(|&&b| b == b' ').count();
        if lead == line.len() {
            continue;
        }
        if lead < kp.col {
            break;
        }
        last = l;
    }
    let mut text = format!("{indent}env:{nl}");
    for v in vars {
        text.push_str(&format!("{indent}  {v}{nl}"));
    }
    if last < idx.line_starts.len() {
        // Insert at the start of the next line
        let at = idx.line_start(last + 1);
        return Some(TextEdit { start: at, end: at, new_text: text });
    }
    // The last line has no terminator
    let at = idx.src.len();
    Some(TextEdit { start: at, end: at, new_text: format!("{nl}{}", text.strip_suffix(nl).unwrap_or(&text)) })
}

#[cfg(test)]
mod tests {
    use super::*;
    use jactionlint_workflow::ast::Pos;

    #[test]
    fn names_the_script_may_assign() {
        let script = "A=1; B+=x; C[0]=y; read -r D; echo \"$E ${F} ${#G} ${H:=z}\" ${{ env.I }}";
        let s = Str { value: script.to_string(), pos: Pos { line: 1, col: 1 }, ..Default::default() };
        let names = script_names(script, &scan_exprs(&s));
        let mut written: Vec<&str> = names.written.iter().map(String::as_str).collect();
        written.sort();
        // Bare words count as assigned (x, y, z, the commands): the check errs on the side of a name being taken
        assert_eq!(written, ["a", "b", "c", "d", "echo", "h", "r", "read", "x", "y", "z"]);
        for w in ["e", "f", "g"] {
            assert!(names.words.contains(w), "{w}");
        }
        assert!(!names.words.contains("i"), "the expression is not part of the script");
    }
}
