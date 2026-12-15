//! The port of rule_expression_delimiters.go: text which is meant to be an expression but is not one, because its
//! delimiters are wrong. GitHub expands `${{ }}` only. Everything else reaches the action, the environment variable or
//! the condition as written, so the workflow does not do what its author meant and nothing says so.
//!
//! It reports, with the one ID "malformed-expression-delimiters":
//!
//! - `${ github.ref }`: one brace instead of two. The fix writes `${{ github.ref }}`.
//! - `$ {{ github.sha }}` and `${ { github.sha }}`: a space between the `$` and the braces. The fix removes it.
//! - `{{ github.sha }}`: no `$`. The fix adds it.
//! - with the option pedantic, `$HOME` and `${HOME}` in a `with:` value: no shell expands them there.
//!
//! The first three are reported only when the text inside starts with the name of a context or a function of
//! expressions, so that the templates of Go, Jinja and Helm (`{{ .Values.x }}`) and the shell syntax (`${VAR}`) are
//! never reported. A `run:` script is never looked at: it is shell. The inputs which hold code (`script`, `command`,
//! ...) are not looked at either, because the code may use `${...}` for itself.
//!
//! The fixes which insert text (`${ x }` and `{{ x }}`) need to know how the scalar is written (`yamlSiteIndex` of
//! fix_scalar.go), which comes with the fixes in step 11: until then those findings have no fix, unless one of the
//! reasons found before the scalar is looked at says why there is none. The fix of `$ {{`, which only removes text,
//! is attached as in v2.

use std::sync::LazyLock;

use jactionlint_core::{Fix, NoFix, NoFixCode, TextEdit};
use jactionlint_expr::{ExprLexer, ExprParser};
use jactionlint_workflow::ast::{Exec, Job, Pos, Step, Str, Workflow};
use regex::Regex;

use crate::pass::{Pass, VisitResult};
use crate::rule::{ActionScope, Rule, RuleBase, RuleFactory};
use crate::support::exprs::scan_exprs;
use crate::support::helpers::quote;
use crate::support::source::{SourceIndex, value_position};
use crate::support::walk::{walk_concurrency, walk_container, walk_env, walk_strategy};

const ID: &str = "malformed-expression-delimiters";

/// `RuleExpressionDelimiters`.
pub struct RuleExpressionDelimiters {
    base: RuleBase,
    src: Option<SourceIndex>,
    /// Whether the file is the metadata of a composite action, where github.action_path exists.
    in_action: bool,
}

/// `delimiterStart`: what an expression starts with: a context and a property, or a function. (`\s` of Go is ASCII.)
static DELIMITER_START: LazyLock<Regex> = LazyLock::new(|| {
    Regex::new(r"^[\t\n\x0C\r ]*(?:(?:github|env|vars|secrets|matrix|needs|steps|job|jobs|runner|inputs|strategy)(?:\.[A-Za-z_*]|\[)|(?:contains|startsWith|endsWith|format|join|toJSON|fromJSON|hashFiles)\()").unwrap()
});

/// `spacedDollar`: the characters between the `$` and the `{{` of `$ {{` and `${ {`.
static SPACED_DOLLAR: LazyLock<Regex> = LazyLock::new(|| Regex::new(r"^(?:[ \t]+\{\{|\{[ \t]+\{)").unwrap());

/// `shellVar`.
static SHELL_VAR: LazyLock<Regex> =
    LazyLock::new(|| Regex::new(r"^\$(?:([A-Za-z_][A-Za-z0-9_]*)|\{([A-Za-z_][A-Za-z0-9_]*)\})").unwrap());

/// `codeInputWords`: the words in the name of an input which hold code of a shell or a language.
const CODE_INPUT_WORDS: &[&str] = &[
    "script",
    "scripts",
    "command",
    "commands",
    "cmd",
    "cmds",
    "args",
    "arguments",
    "exec",
    "eval",
    "shell",
    "hook",
    "hooks",
    "before",
    "after",
    "instructions",
    "options",
    "flags",
    "entrypoint",
    "expression",
    "query",
    "code",
    "pre",
    "post",
];

/// `inputHoldsCode`: whether the input of an action is a script, a command line or a similar text which the action
/// passes to a shell or an interpreter, in which `${...}` has a meaning of its own. The name is split into words at
/// `-`, `_`, `.` and the capitals of camelCase (afterBuild). `run` is code at the end of a name (pre-run) or alone,
/// not in run-id or run-number.
pub fn input_holds_code(name: &str) -> bool {
    let mut words: Vec<String> = Vec::new();
    let mut cur = String::new();
    let mut flush = |cur: &mut String| {
        if !cur.is_empty() {
            words.push(cur.to_lowercase());
            cur.clear();
        }
    };
    for r in name.chars() {
        match r {
            '-' | '_' | '.' => flush(&mut cur),
            'A'..='Z' => {
                flush(&mut cur);
                cur.push(r);
            }
            _ => cur.push(r),
        }
    }
    flush(&mut cur);
    words
        .iter()
        .enumerate()
        .any(|(i, w)| CODE_INPUT_WORDS.contains(&w.as_str()) || (w == "run" && i == words.len() - 1))
}

/// `contextOfRunnerVariable`: the expression with the value of a default environment variable of the runner.
fn context_of_runner_variable(name: &str) -> Option<&'static str> {
    Some(match name {
        "GITHUB_WORKSPACE" => "github.workspace",
        "GITHUB_SHA" => "github.sha",
        "GITHUB_REF" => "github.ref",
        "GITHUB_REF_NAME" => "github.ref_name",
        "GITHUB_REF_TYPE" => "github.ref_type",
        "GITHUB_REPOSITORY" => "github.repository",
        "GITHUB_REPOSITORY_OWNER" => "github.repository_owner",
        "GITHUB_RUN_ID" => "github.run_id",
        "GITHUB_RUN_NUMBER" => "github.run_number",
        "GITHUB_RUN_ATTEMPT" => "github.run_attempt",
        "GITHUB_ACTOR" => "github.actor",
        "GITHUB_EVENT_NAME" => "github.event_name",
        "GITHUB_HEAD_REF" => "github.head_ref",
        "GITHUB_BASE_REF" => "github.base_ref",
        "GITHUB_SERVER_URL" => "github.server_url",
        "GITHUB_API_URL" => "github.api_url",
        "GITHUB_JOB" => "github.job",
        "GITHUB_WORKFLOW" => "github.workflow",
        "GITHUB_TRIGGERING_ACTOR" => "github.triggering_actor",
        "RUNNER_TEMP" => "runner.temp",
        "RUNNER_OS" => "runner.os",
        "RUNNER_ARCH" => "runner.arch",
        "RUNNER_NAME" => "runner.name",
        "RUNNER_TOOL_CACHE" => "runner.tool_cache",
        "RUNNER_DEBUG" => "runner.debug",
        "RUNNER_ENVIRONMENT" => "runner.environment",
        "GITHUB_TOKEN" => "github.token",
        "GITHUB_EVENT_PATH" => "github.event_path",
        "GITHUB_ACTION_REPOSITORY" => "github.action_repository",
        "GITHUB_RETENTION_DAYS" => "github.retention_days",
        _ => return None,
    })
}

/// `delimiterNoFix`.
fn delimiter_no_fix(why: &str) -> NoFix {
    NoFix { code: NoFixCode::UnsupportedShape, reason: why.to_string(), option: String::new() }
}

/// `delimiterEdit`: an edit at offsets of the value of a string.
struct DelimiterEdit {
    start: usize,
    end: usize,
    text: &'static str,
}

/// `closingBrace`: the offset of the `}` which closes the text that starts at `i`, or `None`. Parentheses, brackets
/// and strings in single quotes are skipped, as in an expression.
fn closing_brace(v: &[u8], mut i: usize) -> Option<usize> {
    let mut depth = 0i32;
    while i < v.len() {
        match v[i] {
            b'\'' => {
                i += 1;
                while i < v.len() {
                    if v[i] == b'\'' {
                        if i + 1 < v.len() && v[i + 1] == b'\'' {
                            i += 2;
                            continue;
                        }
                        break;
                    }
                    i += 1;
                }
            }
            b'(' | b'[' => depth += 1,
            b')' | b']' => depth -= 1,
            b'{' => return None,
            b'}' => {
                if depth <= 0 {
                    return Some(i);
                }
            }
            b'\n' => return None,
            _ => {}
        }
        i += 1;
    }
    None
}

impl RuleExpressionDelimiters {
    /// `NewRuleExpressionDelimiters`.
    pub fn new(src: Option<&[u8]>) -> RuleExpressionDelimiters {
        RuleExpressionDelimiters {
            base: RuleBase::new(
                ID,
                "Checks for expressions written with the wrong delimiters, like \"${ github.ref }\" or \"{{ github.sha }}\"",
            ),
            src: src.map(SourceIndex::new),
            in_action: false,
        }
    }

    fn condition(&mut self, s: Option<&Str>) {
        if let Some(s) = s {
            self.check(s, false);
        }
    }

    fn opt(&mut self, s: Option<&Str>) {
        if let Some(s) = s {
            self.check(s, false);
        }
    }

    /// `pos`: the position of the offset of the value of the string in the source.
    fn pos(&self, s: &Str, off: usize) -> Pos {
        let (line, col) = value_position(self.src.as_ref(), s, off);
        Pos::new(line, col)
    }

    /// `errorIDAt(...).endAt(...)`, with the fix or the reason why there is none.
    fn report(&mut self, s: &Str, off: usize, end: usize, msg: String, fix: FixOutcome) {
        let (pos, endp) = (self.pos(s, off), self.pos(s, end));
        let e = self.base.error_id_at(ID, pos, msg);
        e.end_line = endp.line;
        e.end_column = endp.col;
        match fix {
            FixOutcome::Fix(f) => e.fix = Some(f),
            FixOutcome::NoFix(n) => e.no_fix = Some(n),
            FixOutcome::None => {}
        }
    }

    /// `check`: looks at one string.
    fn check(&mut self, s: &Str, with_input: bool) {
        if !s.value.contains(['{', '$']) {
            return;
        }
        let v = s.value.as_bytes();
        let spans = scan_exprs(s);
        let mut next = 0; // the first span that ends after the offset
        // A value of several lines is a script, and the name of an environment variable is in capitals:
        // `${pull_title}` is a placeholder of the action.
        let pedantic = with_input && !s.value.contains('\n') && self.base.pedantic(ID);
        let mut i = 0;
        while i < v.len() {
            while next < spans.len() && spans[next].end <= i {
                next += 1;
            }
            if next < spans.len() && i >= spans[next].start {
                i = spans[next].end;
                continue;
            }
            match v[i] {
                b'$' => {
                    let rest = &s.value[i + 1..];
                    if rest.starts_with("{{") {
                        // an expression which does not end is reported by the rule "expression"
                        i += 2;
                    } else if let Some(m) = SPACED_DOLLAR.find(rest) {
                        self.spaced(s, i);
                        i += m.end(); // the braces are not a `{{` without a `$`
                    } else if rest.starts_with('{') && DELIMITER_START.is_match(&rest[1..]) {
                        self.single_brace(s, i);
                    } else if pedantic
                        && (i == 0 || v[i - 1] != b'$' && v[i - 1] != b'\\')
                        && let Some(c) = SHELL_VAR.captures(&s.value[i..])
                    {
                        let m0 = c.get(0).unwrap().as_str().to_string();
                        let m1 = c.get(1).map_or("", |m| m.as_str()).to_string();
                        let m2 = c.get(2).map_or("", |m| m.as_str()).to_string();
                        let name = format!("{m1}{m2}");
                        if name == name.to_uppercase() {
                            self.shell_variable(s, i, &m0, if m1.is_empty() { &m2 } else { &m1 });
                        }
                    }
                }
                b'{' => {
                    let at = &s.value[i..];
                    if at.starts_with("{{")
                        && (i == 0 || v[i - 1] != b'$' && v[i - 1] != b'{')
                        && !at.starts_with("{{{")
                        && DELIMITER_START.is_match(&s.value[i + 2..])
                        && s.value[i + 2..].contains("}}")
                    {
                        self.no_dollar(s, i);
                    }
                }
                _ => {}
            }
            i += 1;
        }
    }

    /// `singleBrace`: reports `${ github.ref }`, which starts at the offset.
    fn single_brace(&mut self, s: &Str, off: usize) {
        let v = &s.value;
        let Some(end) = closing_brace(v.as_bytes(), off + 2) else {
            return; // not an expression in braces: some text which looks like one
        };
        let inner = &v[off + 2..end];
        let text = &v[off..end + 1];
        let msg = format!(
            "{} is not an expression: GitHub expands only `${{{{ }}}}` with two braces, so this text reaches the workflow as it is. write `${{{{{inner}}}}}`",
            quote(text)
        );
        let fix = if inner.contains('\n') {
            FixOutcome::NoFix(delimiter_no_fix("the expression spans several lines"))
        } else if ExprParser::new().parse(&mut ExprLexer::new(&format!("{inner}}}}}"))).is_err() {
            FixOutcome::NoFix(delimiter_no_fix(
                "the text in the braces is not a valid expression, so jactionlint cannot tell what was meant",
            ))
        } else {
            self.fix(
                s,
                "Write the expression with two braces",
                off,
                end + 1,
                &[
                    DelimiterEdit { start: off + 2, end: off + 2, text: "{" },
                    DelimiterEdit { start: end, end, text: "}" },
                ],
            )
        };
        self.report(s, off, end + 1, msg, fix);
    }

    /// `spaced`: reports `$ {{` and `${ {`, which start at the offset of the `$`.
    fn spaced(&mut self, s: &Str, off: usize) {
        let v = &s.value;
        let m = SPACED_DOLLAR.find(&v[off + 1..]).map_or("", |m| m.as_str());
        // the part between the `$` and the text of the expression
        let body = &v[off + 1 + m.len()..];
        if !DELIMITER_START.is_match(body) {
            return;
        }
        let Some(end) = body.find("}}") else { return };
        let text = format!("${m}{}", &body[..end + 2]);
        let fixed = format!("${{{{{}", &body[..end + 2]);
        let msg = format!(
            "{} is not an expression: the opening delimiter must be written `${{{{` without a space. write {}",
            quote(&text),
            quote(&fixed)
        );
        let to = off + 1 + m.len() + end + 2;
        // remove the spaces: they follow the `$` in `$ {{` and the first brace in `${ {`
        let (from, spaces) =
            if m.starts_with('{') { (off + 2, &m[1..m.len() - 1]) } else { (off + 1, &m[..m.len() - 2]) };
        let n = spaces.len();
        let fix = self.fix(
            s,
            "Remove the space in the opening delimiter",
            off,
            to,
            &[DelimiterEdit { start: from, end: from + n, text: "" }],
        );
        self.report(s, off, to, msg, fix);
    }

    /// `noDollar`: reports `{{ github.sha }}`, which starts at the offset.
    fn no_dollar(&mut self, s: &Str, off: usize) {
        let v = &s.value;
        let end = v[off + 2..].find("}}").expect("the caller found the end");
        let to = off + 2 + end + 2;
        let text = &v[off..to];
        let msg = format!(
            "{} is not an expression: it has no `$`, and GitHub expands only `${{{{ }}}}`, so this text reaches the workflow as it is. write {}",
            quote(text),
            quote(&format!("${text}"))
        );
        let fix = self.fix(s, "Add the missing $", off, to, &[DelimiterEdit { start: off, end: off, text: "$" }]);
        self.report(s, off, to, msg, fix);
    }

    /// `shellVariable`: reports (with the option pedantic) `$HOME` or `${HOME}` in an input of an action.
    fn shell_variable(&mut self, s: &Str, off: usize, m0: &str, name: &str) {
        let usage = if name == "GITHUB_ACTION_PATH" && self.in_action {
            // the context exists only in a composite action
            "use `${{ github.action_path }}`".to_string()
        } else if let Some(ctx) = context_of_runner_variable(name) {
            format!("use `${{{{ {ctx} }}}}`")
        } else if name.starts_with("GITHUB_")
            || name.starts_with("RUNNER_")
            || name == "HOME"
            || name == "PATH"
            || name == "USER"
        {
            "no context has it (`env` has only the variables the workflow sets), so compute it in an earlier step and pass it as an output".to_string()
        } else {
            format!("pass it with `${{{{ env.{name} }}}}`, which reads a variable of the workflow, the job or the step")
        };
        // Advice only: the text may be meant as it is, and where the value comes from is a choice, so the rule has no
        // fix for it
        let msg = format!(
            "{} is not expanded here: GitHub passes the value of this input as it is, and no shell reads it. {usage}",
            quote(m0)
        );
        self.report(s, off, off + m0.len(), msg, FixOutcome::None);
    }

    /// `fix`: the fix made of the edits. The edits are at offsets of the value of the string, inside the region
    /// [from, to) of it. The region must be written in the file exactly as it is in the value: when the scalar has
    /// escapes or folded lines in the region, or cannot hold the inserted text, no fix is offered and the finding says
    /// why.
    fn fix(&self, s: &Str, description: &str, from: usize, to: usize, edits: &[DelimiterEdit]) -> FixOutcome {
        let Some(idx) = self.src.as_ref().filter(|x| x.valid) else { return FixOutcome::None };
        let base = idx.value_offset(s, from).filter(|&b| {
            b + (to - from) <= idx.src.len() && idx.src[b..b + (to - from)] == s.value.as_bytes()[from..to]
        });
        let Some(base) = base else {
            return FixOutcome::NoFix(delimiter_no_fix(
                "the text is written in a way the fix cannot follow exactly (escapes or folded lines)",
            ));
        };
        let mut fix = Fix { description: description.to_string(), unsafe_: false, edits: Vec::new() };
        for ed in edits {
            if !ed.text.is_empty() {
                // TODO(step 11): `rule.src.sites().at(start)` and `site.Insert` of fix_scalar.go tell how the scalar
                // is written and how the text is inserted in it ("the fix cannot tell how the scalar is written", "the
                // scalar is written in a way that cannot hold the text of the fix (a flow collection)"). Until then the
                // finding has no fix.
                return FixOutcome::None;
            }
            fix.edits.push(TextEdit {
                start: base + ed.start - from,
                end: base + ed.end - from,
                new_text: String::new(),
            });
        }
        FixOutcome::Fix(fix)
    }
}

/// What [`RuleExpressionDelimiters::fix`] found.
enum FixOutcome {
    Fix(Fix),
    NoFix(NoFix),
    /// No fix and no reason (v2 attaches no fix to a source which cannot be indexed).
    None,
}

impl Pass for RuleExpressionDelimiters {
    fn visit_workflow_pre(&mut self, n: &Workflow) -> VisitResult {
        self.in_action = n.action.is_some();
        self.opt(n.name.as_ref());
        self.opt(n.run_name.as_ref());
        let mut ss = Vec::new();
        walk_env(n.env.as_ref(), &mut |s| ss.push(s.clone()));
        walk_concurrency(n.concurrency.as_ref(), &mut |s| ss.push(s.clone()));
        for s in &ss {
            self.check(s, false);
        }
        Ok(())
    }

    fn visit_job_pre(&mut self, n: &Job) -> VisitResult {
        self.opt(n.name.as_ref());
        self.condition(n.if_.as_ref());
        let mut ss: Vec<Str> = Vec::new();
        {
            let mut f = |s: &Str| ss.push(s.clone());
            if let Some(r) = &n.runs_on {
                for l in r.labels.iter().flatten() {
                    f(l);
                }
                r.labels_expr.iter().for_each(&mut f);
                r.group.iter().for_each(&mut f);
            }
            if let Some(e) = &n.environment {
                e.name.iter().for_each(&mut f);
                e.expression.iter().for_each(&mut f);
                e.url.iter().for_each(&mut f);
                if let Some(d) = &e.deployment {
                    d.expression.iter().for_each(&mut f);
                }
            }
            walk_concurrency(n.concurrency.as_ref(), &mut f);
            for o in n.outputs.iter().flat_map(|m| m.values()) {
                f(&o.name);
                f(&o.value);
            }
            walk_env(n.env.as_ref(), &mut f);
            if let Some(c) = &n.container {
                walk_container(c, &mut f);
            }
            if let Some(s) = &n.services {
                for s in s.value.iter().flat_map(|m| m.values()) {
                    f(&s.name);
                    walk_container(&s.container, &mut f);
                }
                s.expression.iter().for_each(&mut f);
            }
            if let Some(s) = &n.strategy {
                walk_strategy(s, &mut f);
            }
            if let Some(c) = &n.workflow_call {
                // the workflow it calls may pass the text to a shell
                for i in c.inputs.iter().flat_map(|m| m.values()) {
                    f(&i.value);
                }
                for i in c.secrets.iter().flat_map(|m| m.values()) {
                    f(&i.value);
                }
            }
        }
        for s in &ss {
            self.check(s, false);
        }
        Ok(())
    }

    fn visit_step(&mut self, n: &Step) -> VisitResult {
        self.opt(n.name.as_ref());
        self.condition(n.if_.as_ref());
        let mut ss = Vec::new();
        walk_env(n.env.as_ref(), &mut |s| ss.push(s.clone()));
        for s in &ss {
            self.check(s, false);
        }
        match &n.exec {
            Some(Exec::Run(r)) => self.opt(r.working_directory.as_ref()),
            Some(Exec::Action(e)) => {
                let mut names: Vec<&String> = e.inputs.iter().flat_map(|m| m.keys()).collect();
                names.sort();
                for name in names {
                    let input = &e.inputs.as_ref().unwrap()[name];
                    // The keys of the map are in lower case. The name as written tells the words of a camelCase name
                    // (afterBuild).
                    if !input_holds_code(&input.name.value) {
                        self.check(&input.value, true);
                    }
                }
            }
            _ => {}
        }
        Ok(())
    }
}

impl Rule for RuleExpressionDelimiters {
    fn base(&self) -> &RuleBase {
        &self.base
    }
    fn base_mut(&mut self) -> &mut RuleBase {
        &mut self.base
    }
}

/// The factory of the rule, which `rule::PORTED` lists.
pub static FACTORY: RuleFactory = RuleFactory {
    name: ID,
    ids: &[ID],
    action: ActionScope::Applies,
    action_except: &[],
    new: |env| vec![Box::new(RuleExpressionDelimiters::new(Some(env.src)))],
};

#[cfg(test)]
mod tests;
