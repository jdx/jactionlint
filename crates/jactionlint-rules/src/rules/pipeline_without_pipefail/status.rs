//! rule_pipeline_without_pipefail_status.go and `readsPipestatus`: whether a script looks at the status of the stage
//! of a pipeline which hides a failure, through PIPESTATUS.

use std::sync::LazyLock;

use jactionlint_core::gofmt::go_atoi;
use jactionlint_shell::runscript::{Pipeline, Script};
use jactionlint_workflow::ast::go_space;
use regex::Regex;

/// `reStatusAssign`: the whole statement `rc=${PIPESTATUS[0]}` (also `local`, `declare`, `export` and `readonly` in
/// front, and `$PIPESTATUS`). Arrays and other expressions are not followed.
static STATUS_ASSIGN_RE: LazyLock<Regex> = LazyLock::new(|| {
    Regex::new(
        r#"^(?:(?:local|declare|export|readonly)[\t\n\f\r ]+)?([A-Za-z_][A-Za-z0-9_]*)=["']?\$\{?PIPESTATUS(?:\[(-?[0-9]+)\])?\}?["']?[\t\n\f\r ]*$"#,
    )
    .unwrap()
});

/// `reCheckLine`: a line that tests or returns a status: a test (`[`, `[[`, `test`, `((`), `exit` or `return`,
/// optionally behind `if`, `elif`, `while`, `until`, `!` or `then`.
static CHECK_LINE_RE: LazyLock<Regex> = LazyLock::new(|| {
    Regex::new(
        r"^[\t\n\f\r ]*(?:(?:if|elif|while|until|then|!)[\t\n\f\r ]+)*(?:\[\[?[\t\n\f\r ]|test[\t\n\f\r ]|\(\(|exit(?-u:\b)|return(?-u:\b))",
    )
    .unwrap()
});

/// `reTrailingComment`: a comment that ends a statement (`rc=${PIPESTATUS[0]} # keep`).
static TRAILING_COMMENT_RE: LazyLock<Regex> = LazyLock::new(|| Regex::new(r"[\t\n\f\r ]#.*$").unwrap());

/// `rePipestatusRef`: a use of PIPESTATUS: `$PIPESTATUS`, `${PIPESTATUS}`, `${PIPESTATUS[1]}`, `${PIPESTATUS[@]}`.
/// The `$` is required, and `${#PIPESTATUS[@]}` (the count) does not match.
static PIPESTATUS_REF_RE: LazyLock<Regex> = LazyLock::new(|| Regex::new(r"\$\{?PIPESTATUS(?:\[([^\]]*)\])?").unwrap());

/// Whether the index `n` of PIPESTATUS names the stage: as is, or counted from the end when negative.
fn names_stage(n: i64, stages: usize, stage: i64) -> bool {
    n == stage || (n < 0 && stages as i64 + n == stage)
}

/// `readsPipestatus`: the command right after the pipeline looks at the status of the stage that hides a failure:
/// `make | tee log; rc=${PIPESTATUS[0]}`. `$PIPESTATUS` is the first stage, an index is the stage it names, `@` and
/// `*` are all of them; an index that is not a number (`${PIPESTATUS[$i]}`) may name any stage.
fn reads_pipestatus(s: &Script, p: &Pipeline, stage: i64) -> bool {
    if stage < 0 {
        return true;
    }
    let mut rest = s.source.get(p.loc.end..).unwrap_or_default();
    // the next statement: skip what ends the pipeline, blank lines and comments
    loop {
        rest = rest.trim_start_matches([' ', '\t', '\r', '\n', ';']);
        if !rest.starts_with('#') {
            break;
        }
        let Some(i) = rest.find('\n') else { return false };
        rest = &rest[i..];
    }
    let end = rest.find([';', '\n']).unwrap_or(rest.len());
    for m in PIPESTATUS_REF_RE.captures_iter(&rest[..end]) {
        let m1 = m.get(1).map_or("", |g| g.as_str());
        let mut idx = m1.trim_matches(go_space);
        if m1.is_empty() && !m[0].ends_with(']') {
            idx = "0";
        }
        match go_atoi(idx) {
            Err(_) => return true, // @, * or an expression
            Ok(n) if names_stage(n, p.stages.len(), stage) => return true,
            Ok(_) => {}
        }
    }
    false
}

/// `followsPipestatus`: looks at the statement right after the pipeline. The first flag is whether it copies the
/// status of the stage that hides the failure into a plain variable (`rc=${PIPESTATUS[0]}`), and then the second
/// whether the script checks the variable later: in a test, an arithmetic condition, `exit` or `return`. It is
/// conservative: the variable must not be assigned again before the check.
fn follows_pipestatus(s: &Script, p: &Pipeline, stage: i64) -> (bool, bool) {
    if stage < 0 {
        return (false, false);
    }
    let src = s.source.as_str();
    let b = src.as_bytes();
    let mut pos = p.loc.end.min(b.len());
    // skip what ends the pipeline, blank lines and comments
    loop {
        while pos < b.len() && b" \t\r\n;".contains(&b[pos]) {
            pos += 1;
        }
        if pos < b.len() && b[pos] == b'#' {
            let Some(i) = b[pos..].iter().position(|&c| c == b'\n') else { return (false, false) };
            pos += i;
            continue;
        }
        break;
    }
    let end = pos + b[pos..].iter().position(|&c| c == b';' || c == b'\n').unwrap_or(b.len() - pos);
    let mut stmt = &src[pos..end];
    if let Some(m) = TRAILING_COMMENT_RE.find(stmt) {
        stmt = &stmt[..m.start()];
    }
    let Some(m) = STATUS_ASSIGN_RE.captures(stmt.trim_matches(go_space)) else { return (false, false) };
    match m.get(2) {
        Some(g) if !g.as_str().is_empty() => match go_atoi(g.as_str()) {
            Ok(n) if names_stage(n, p.stages.len(), stage) => {}
            _ => return (false, false),
        },
        _ => {
            if stage != 0 {
                return (false, false);
            }
        }
    }
    let name = &m[1];
    let reassign = s.assignments.iter().filter(|a| a.name == name && a.loc.offset >= end).map(|a| a.loc.offset).min();
    let name_re = regex::escape(name);
    let re_use = Regex::new(&format!(r"\$\{{?{name_re}(?-u:\b)|\(\(.*(?-u:\b){name_re}(?-u:\b)")).unwrap();
    for loc in re_use.find_iter(&src[end..]) {
        let off = end + loc.start();
        if reassign.is_some_and(|r| off > r) {
            return (true, false);
        }
        let ls = src[..off].rfind('\n').map_or(0, |i| i + 1);
        let le = off + src[off..].find('\n').unwrap_or(src.len() - off);
        // the check may follow the use on the same line (`rc=${PIPESTATUS[0]}; exit $rc`): only the statement that
        // holds the use counts, so cut at the last separator before it
        let start = ls + statement_start(&b[ls..off]);
        if CHECK_LINE_RE.is_match(&src[start..le]) {
            return (true, true);
        }
    }
    (true, false)
}

/// `statusHandled`: the script looks at the status of the stage itself. A copy into a plain variable counts only when
/// the variable is checked later, any other read of PIPESTATUS right after the pipeline counts.
pub(super) fn status_handled(s: &Script, p: &Pipeline, stage: i64) -> bool {
    let (simple, checked) = follows_pipestatus(s, p, stage);
    if simple {
        return checked;
    }
    reads_pipestatus(s, p, stage)
}

/// `statementStart`: where the last statement of a line prefix begins: after the last `;`, `&&` or `||` that is not
/// inside a test (`[[ a && b ]]`, `[ a ] ...`, `(( a || b ))`).
fn statement_start(seg: &[u8]) -> usize {
    let mut start = 0;
    let mut depth = 0;
    let mut i = 0;
    while i < seg.len() {
        let rest = &seg[i..];
        if rest.starts_with(b"[[") || rest.starts_with(b"((") {
            depth += 1;
            i += 1;
        } else if rest.starts_with(b"]]") || rest.starts_with(b"))") {
            if depth > 0 {
                depth -= 1;
            }
            i += 1;
        } else if rest[0] == b'['
            && (i == 0 || b" \t;&|".contains(&seg[i - 1]))
            && rest.len() > 1
            && (rest[1] == b' ' || rest[1] == b'\t')
        {
            depth += 1;
        } else if rest[0] == b']' && depth > 0 && i > 0 && (seg[i - 1] == b' ' || seg[i - 1] == b'\t') {
            depth -= 1;
        } else if depth == 0 && rest[0] == b';' {
            start = i + 1;
        } else if depth == 0 && (rest.starts_with(b"&&") || rest.starts_with(b"||")) {
            start = i + 2;
            i += 1;
        }
        i += 1;
    }
    start
}

#[cfg(test)]
mod tests {
    use super::statement_start;

    #[test]
    fn statement_starts() {
        assert_eq!(statement_start(b"rc=1; exit "), 5);
        assert_eq!(statement_start(b"[[ -n x && "), 0);
        assert_eq!(statement_start(b"(( x || "), 0);
        assert_eq!(statement_start(b"a && "), 4);
        assert_eq!(statement_start(b"[ a ] && "), 8);
    }
}
