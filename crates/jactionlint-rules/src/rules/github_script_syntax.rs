//! The port of rule_github_script_syntax.go: the JavaScript of the `script` input of actions/github-script is checked
//! for syntax errors with `node --check`.
//!
//! The action runs the script as the body of an async function, so the script is checked wrapped the same way, with
//! the arguments of the version of the action (`github`, `context`, `core`, ...), which it cannot declare again. An
//! expression `${{ }}` is replaced by underscores of the same length; a script whose expressions cannot be replaced
//! soundly is not checked (see [`github_script_source`]). The rule needs node 20 or later in the PATH; without it the
//! rule does nothing.

use std::collections::HashMap;
use std::sync::{Arc, LazyLock, Mutex};

use jactionlint_core::Error;
use jactionlint_core::gofmt::go_equal_fold;
use jactionlint_workflow::ast::{Exec, Pos, Step, Str, Workflow};
use jactionlint_workflow::uses::{UsesKind, UsesRef};
use regex::Regex;

use crate::external::{ExternalCommand, ExternalTool};
use crate::pass::{Pass, VisitResult};
use crate::rule::{ActionScope, Rule, RuleBase, RuleFactory};
use crate::support::helpers::rule_enabled;

/// `RuleGithubScriptSyntax`.
pub struct RuleGithubScriptSyntax {
    base: RuleBase,
    cmd: ExternalCommand,
    tool: Arc<ExternalTool>,
    /// The findings of the commands, which their threads report.
    found: Arc<Mutex<Vec<Error>>>,
}

/// `githubScriptOf`: the script of a step of actions/github-script and the names which the action passes to it.
pub fn github_script_of(n: &Step) -> Option<(&Str, Vec<&'static str>)> {
    let Some(Exec::Action(e)) = &n.exec else { return None };
    let uses = e.uses.as_ref()?;
    if uses.contains_expression() {
        return None;
    }
    let u = UsesRef::parse(&uses.value);
    if u.kind != UsesKind::Action || !go_equal_fold(&u.canonical_name(), "actions/github-script") {
        return None;
    }
    let input = e.inputs.as_ref()?.get("script")?;
    if input.value.value.trim().is_empty() {
        return None;
    }
    Some((&input.value, github_script_arguments(&u.reference)))
}

/// `githubScriptObserver`: counts the scripts that would have been checked when node is not available.
struct GithubScriptObserver {
    tool: Arc<ExternalTool>,
}

impl Pass for GithubScriptObserver {
    fn visit_step(&mut self, n: &Step) -> VisitResult {
        if let Some((script, _)) = github_script_of(n)
            && !github_script_source(&script.value).is_empty()
        {
            self.tool.skip();
        }
        Ok(())
    }
}

/// `githubScriptSource`: the script as node gets it, each expression replaced by underscores of the same length, or
/// an empty string when the script is not checked: an expression is not closed, spans lines, has `}}` in a string of
/// the expression, or touches a letter, a digit, `_` or `$` (the value could continue a number or a name).
pub fn github_script_source(src: &str) -> String {
    if !src.contains("${{") {
        return src.to_string();
    }
    let mut b = String::new();
    let mut src = src;
    loop {
        let Some(start) = src.find("${{") else {
            b.push_str(src);
            return b;
        };
        let bytes = src.as_bytes();
        // The end of the expression: the first "}}" outside a string with single quotes, as GitHub finds it
        let mut end = None;
        let mut in_string = false;
        for i in start + 3..bytes.len() {
            if bytes[i] == b'\'' {
                in_string = !in_string;
            } else if !in_string && bytes[i] == b'}' && bytes[i - 1] == b'}' && i > start + 3 {
                end = Some(i + 1);
                break;
            }
        }
        let Some(end) = end else { return String::new() };
        let expr = &src[start..end];
        if expr.contains('\n') || expr[3..expr.len() - 2].contains("}}") {
            return String::new();
        }
        if start > 0 && is_script_name_char(bytes[start - 1]) || end < bytes.len() && is_script_name_char(bytes[end]) {
            return String::new();
        }
        b.push_str(&src[..start]);
        b.extend(std::iter::repeat_n('_', expr.len()));
        src = &src[end..];
    }
}

/// `isScriptNameChar`: the byte can be part of a name or of a number in JavaScript.
fn is_script_name_char(c: u8) -> bool {
    c == b'_' || c == b'$' || c.is_ascii_alphanumeric() || c >= 0x80
}

static MAJOR_RE: LazyLock<Regex> = LazyLock::new(|| Regex::new(r"^v?([0-9]{1,3})(?:\.[0-9]+){0,2}$").unwrap());

/// `githubScriptArguments`: the names which the action passes to the script. A reference which does not tell the
/// version (a commit, a branch) gets the ones every version has.
pub fn github_script_arguments(r: &str) -> Vec<&'static str> {
    let mut args = vec!["context", "core", "github", "io", "require"];
    let Some(m) = MAJOR_RE.captures(r) else { return args };
    let Ok(major) = m[1].parse::<u32>() else { return args };
    if major >= 3 {
        args.push("glob");
    }
    if major >= 4 {
        args.extend(["exec", "__original_require__"]);
    }
    if major >= 8 {
        args.push("octokit");
    }
    if major >= 9 {
        args.push("getOctokit");
    }
    args
}

/// `nodeSyntaxError`: what `node --check` prints for a syntax error.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct NodeSyntaxError {
    pub msg: String,
    /// The line of the script, 1-based, 0 when unknown.
    pub line: usize,
    /// The column in UTF-16 units, 0-based.
    pub col: usize,
    /// The number of carets.
    pub n: usize,
}

static NODE_LOCATION_RE: LazyLock<Regex> = LazyLock::new(|| Regex::new(r"^\[stdin\]:([0-9]+)$").unwrap());

fn utf16_len(s: &str) -> usize {
    s.chars().map(char::len_utf16).sum()
}

/// `parseNodeSyntaxError`: reads the output of `node --check`.
pub fn parse_node_syntax_error(out: &str) -> Option<NodeSyntaxError> {
    let mut e = NodeSyntaxError::default();
    let out = out.replace("\r\n", "\n");
    let lines: Vec<&str> = out.split('\n').collect();
    for (i, l) in lines.iter().enumerate() {
        if let Some(m) = NODE_LOCATION_RE.captures(l)
            && e.line == 0
            && i + 2 < lines.len()
        {
            let n: usize = m[1].parse().unwrap_or(0);
            let caret = lines[i + 2];
            if let Some(idx) = caret.find('^') {
                e.line = n.saturating_sub(1); // the wrapper has the first line
                e.col = utf16_len(&caret[..idx]);
                e.n = caret.matches('^').count();
            }
            continue;
        }
        if let Some(msg) = l.strip_prefix("SyntaxError: ") {
            e.msg = msg.to_string();
            return (!e.msg.is_empty()).then_some(e);
        }
    }
    None
}

/// `githubScriptRegion`: where node found the error in the workflow file. `src` is the script node got.
fn github_script_region(s: &Str, src: &str, e: &NodeSyntaxError) -> (Option<Pos>, Option<Pos>) {
    if e.line < 1 || s.src.is_none() {
        return (None, None);
    }
    let b = src.as_bytes();
    let mut off = 0;
    for _ in 1..e.line {
        let Some(i) = b[off..].iter().position(|&c| c == b'\n') else { return (None, None) };
        off += i + 1;
    }
    // Columns are in UTF-16 units
    let (mut so, mut units) = (off, 0);
    while so < b.len() && b[so] != b'\n' && units < e.col {
        let c = src[so..].chars().next().expect("a character boundary");
        units += c.len_utf16();
        so += c.len_utf8();
    }
    let Some((l, c)) = s.value_at(so) else { return (None, None) };
    let start = Pos::new(l, c);
    let mut eo = so;
    // The carets of node are UTF-16 units too: a character outside the BMP is two of them
    let mut units = 0;
    while units < e.n.max(1) && eo < b.len() && b[eo] != b'\n' {
        let c = src[eo..].chars().next().expect("a character boundary");
        units += c.len_utf16();
        eo += c.len_utf8();
    }
    let end = s.value_at(eo).map(|(l, c)| Pos::new(l, c));
    (Some(start), end)
}

/// `nodeUsable`: whether each node executable is version 20 or later, kept for the process.
static NODE_USABLE: LazyLock<Mutex<HashMap<String, bool>>> = LazyLock::new(Mutex::default);

/// `nodeIsRecent`.
pub fn node_is_recent(path: &str) -> bool {
    if let Some(v) = NODE_USABLE.lock().unwrap().get(path) {
        return *v;
    }
    let mut ok = false;
    if let Ok(out) = std::process::Command::new(path).arg("--version").stderr(std::process::Stdio::null()).output()
        && out.status.success()
    {
        // fmt.Sscanf(.., "v%d", &major)
        let s = String::from_utf8_lossy(&out.stdout);
        if let Some(rest) = s.trim().strip_prefix('v') {
            let (sign, digits) = match rest.strip_prefix(['+', '-']) {
                Some(d) => (if rest.starts_with('-') { -1 } else { 1 }, d),
                None => (1, rest),
            };
            let n: String = digits.chars().take_while(char::is_ascii_digit).collect();
            if let Ok(major) = n.parse::<i64>() {
                ok = sign * major >= 20;
            }
        }
    }
    NODE_USABLE.lock().unwrap().insert(path.to_string(), ok);
    ok
}

impl RuleGithubScriptSyntax {
    fn check(&mut self, script: &Str, args: &[&str]) {
        let src = github_script_source(&script.value);
        if src.is_empty() {
            return;
        }
        self.tool.checked();
        // The wrapper is one line, so the line of node is the line of the script plus one
        let wrapped = format!("(async function({}) {{\n{src}\n}})\n", args.join(", "));
        let pos = script.pos;
        if self.base.debug_enabled() {
            self.base
                .debug(&format!("{pos}: Running node --check for the script of actions/github-script:\n{wrapped}"));
        }
        let found = self.found.clone();
        let script = script.clone();
        self.cmd.run(&["--check".to_string(), "-".to_string()], wrapped, move |out| {
            // node could not check it (it crashed, or is gone): nothing is known about the script
            let Ok(out) = out else { return Ok(()) };
            let Some(mut e) = parse_node_syntax_error(&String::from_utf8_lossy(&out)) else { return Ok(()) };
            if e.line > src.matches('\n').count() + 1 {
                // node found the error in the closing lines of the wrapper: the script is not complete
                e.msg = "Unexpected end of input".to_string();
                (e.line, e.col, e.n) = (0, 0, 0);
            }
            let (start, end) = github_script_region(&script, &src, &e);
            let start = start.unwrap_or(pos);
            let mut f = Error::new(
                "github-script-syntax",
                "github-script-syntax",
                start.line,
                start.col,
                format!("the script of actions/github-script has a syntax error: {}", e.msg),
            );
            if let Some(end) = end {
                f.end_line = end.line;
                f.end_column = end.col;
            }
            found.lock().unwrap().push(f);
            Ok(())
        });
    }
}

impl Pass for RuleGithubScriptSyntax {
    fn visit_workflow_post(&mut self, _n: &Workflow) -> VisitResult {
        let res = self.cmd.wait();
        let found = std::mem::take(&mut *self.found.lock().unwrap());
        for e in found {
            self.base.push(e);
        }
        res
    }

    fn visit_step(&mut self, n: &Step) -> VisitResult {
        let Some((script, args)) = github_script_of(n) else { return Ok(()) };
        self.check(script, &args);
        Ok(())
    }
}

impl Rule for RuleGithubScriptSyntax {
    fn base(&self) -> &RuleBase {
        &self.base
    }
    fn base_mut(&mut self) -> &mut RuleBase {
        &mut self.base
    }
}

/// The factory of the rule, which `rule::PORTED` lists.
pub static FACTORY: RuleFactory = RuleFactory {
    name: "github-script-syntax",
    ids: &["github-script-syntax"],
    action: ActionScope::Applies,
    action_except: &[],
    new: |env| {
        if !rule_enabled(env.config.as_deref(), "github-script-syntax") {
            return vec![]; // turned off: node is not needed, and a missing node is not worth a note
        }
        let t = env.external.tools.node.clone();
        // node writes the syntax error to stderr
        let cmd = match env.external.proc.new_command_runner("node", true) {
            Ok(c) => c,
            Err(_) => {
                env.skip("node was not found, so the scripts of actions/github-script are not checked");
                t.missing();
                env.observe(Box::new(GithubScriptObserver { tool: t }));
                return vec![];
            }
        };
        if !node_is_recent(&cmd.exe) {
            env.skip("node is older than version 20, so it may not know the syntax that the scripts use");
            t.missing();
            env.observe(Box::new(GithubScriptObserver { tool: t }));
            return vec![];
        }
        t.found();
        vec![Box::new(RuleGithubScriptSyntax {
            base: RuleBase::new(
                "github-script-syntax",
                "Checks the JavaScript of the script of actions/github-script for syntax errors with node --check",
            ),
            cmd,
            tool: t,
            found: Arc::default(),
        })]
    },
};

#[cfg(test)]
mod tests;
