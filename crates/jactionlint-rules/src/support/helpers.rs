//! Small helpers which a rule file of one family defines and the rules of another family use. Each names the Go file
//! it comes from. `usesOfStep` and `inputValue` (rule_run_exprs.go) are [`step_action`](super::posture::step_action)
//! and [`action_input`](super::posture::action_input), which they duplicate.

use std::sync::{Arc, LazyLock};

use jactionlint_config::Config;
use jactionlint_core::gofmt::go_to_lower;
use jactionlint_data::runner_labels::{RunnerOsCompat, default_runner_os_compat};
use jactionlint_expr::ExprNode;
use jactionlint_shell::runscript::{Command, Word};
use jactionlint_workflow::ast::{Event, Str, Workflow};
use regex::Regex;

use super::refs::{ExprRef, expr_refs, ref_covers, string_expr_refs};

/// `Config.RuleEnabled` with a configuration which may be missing (Go calls the method on a nil `*Config`): the rule
/// is enabled as with the default configuration. The factories call it with `env.config.as_deref()`, the rules with
/// `self.base.config()`.
pub fn rule_enabled(cfg: Option<&Config>, id: &str) -> bool {
    match cfg {
        Some(c) => c.rule_enabled(id),
        None => Config::default().rule_enabled(id),
    }
}

/// `quote` (rule_github_env.go): the text in double quotes, without escaping.
pub fn quote(s: &str) -> String {
    format!("\"{s}\"")
}

/// `set` (rule_multiline_plain_run.go): the words separated by white space, as a set.
pub fn word_set(words: &str) -> std::collections::HashSet<&str> {
    words.split_whitespace().collect()
}

/// `setOption` (rule_pipeline_without_pipefail.go): interprets the arguments of `set`. It returns whether the option,
/// given by its long name (`-o name`) and optionally by a letter (`-e`), is turned on or off by them. `None` when
/// they do not mention it.
pub fn set_option(args: &[Arc<Word>], long: &str, letter: Option<u8>) -> Option<bool> {
    let mut on = None;
    let mut i = 0;
    while i < args.len() {
        let a = args[i].value.as_bytes();
        if a == b"--" {
            break;
        }
        if a.len() < 2 || (a[0] != b'-' && a[0] != b'+') {
            i += 1;
            continue;
        }
        let enable = a[0] == b'-';
        let flags = &a[1..];
        if letter.is_some_and(|l| flags.contains(&l)) {
            on = Some(enable);
        }
        if flags.contains(&b'o') && i + 1 < args.len() {
            i += 1;
            if args[i].value == long {
                on = Some(enable);
            }
        }
        i += 1;
    }
    on
}

/// `chainRoot` (rule_run_exprs.go): the variable a chain of property accesses starts at.
pub fn chain_root(mut n: &ExprNode) -> Option<&ExprNode> {
    loop {
        match n {
            ExprNode::Variable { .. } => return Some(n),
            ExprNode::ObjectDeref { receiver, .. } => n = receiver,
            _ => return None,
        }
    }
}

/// `refsRead` (rule_untrusted_artifact.go): one of the references reads the context path.
pub fn refs_read<T: AsRef<str>>(refs: &[ExprRef], target: &[T]) -> bool {
    refs.iter().any(|r| ref_covers(&r.chain, target))
}

/// `secretRefRe` (rule_cache_poisoning.go): a read of a secret: `secrets.NAME` (group 1), `secrets['NAME']` (group
/// 2), or any other form (`secrets[expr]`, a bare `secrets` as an argument), which leave both groups empty. `\b` and
/// `\s` are ASCII, as in Go.
pub static SECRET_REF_RE: LazyLock<Regex> = LazyLock::new(|| {
    Regex::new(
        r"(?i)(?-u:\b)secrets(?:\.([a-z_][a-z0-9_-]*)|[\t\n\f\r ]*\[[\t\n\f\r ]*'([^']*)'[\t\n\f\r ]*\]|[\t\n\f\r ]*\[|(?-u:\b)[\t\n\f\r ]*\))",
    )
    .unwrap()
});

/// `pullRequestEvents` (rule_concurrency_cancels_prs.go): the events that run for a pull request.
pub const PULL_REQUEST_EVENTS: [&str; 4] =
    ["pull_request", "pull_request_target", "pull_request_review", "pull_request_review_comment"];

/// `onlyWorkflowCall` (rule_concurrency_limits.go): the workflow can be started only by being called.
pub fn only_workflow_call(w: &Workflow) -> bool {
    let on = w.on.as_deref().unwrap_or_default();
    !on.is_empty() && on.iter().all(|e| matches!(e, Event::WorkflowCall(_)))
}

/// `isCopilotSetupSteps` (rule_anonymous_definition.go): the path is the workflow that prepares the environment of
/// the Copilot coding agent.
pub fn is_copilot_setup_steps(path: &str) -> bool {
    // filepath.Base(filepath.ToSlash(path)): on Windows `\` separates too
    let path = jactionlint_config::gopath::to_slash(path);
    let base = path.trim_end_matches('/').rsplit('/').next().unwrap_or_default();
    matches!(go_to_lower(base).as_str(), "copilot-setup-steps.yml" | "copilot-setup-steps.yaml")
}

/// `firstKeyLine` (rule_anonymous_definition.go): the 1-based line of the first key of the top-level mapping of a
/// workflow file. `None` when the source is empty or the mapping is not written in the block style at the first
/// column.
pub fn first_key_line(src: &[u8]) -> Option<usize> {
    if src.is_empty() {
        return None;
    }
    for (i, l) in src.split(|&b| b == b'\n').enumerate() {
        // a UTF-8 byte order mark is not part of the first line
        let l = if i == 0 { l.strip_prefix(b"\xef\xbb\xbf").unwrap_or(l) } else { l };
        let n = l.iter().rposition(|b| !matches!(b, b'\r' | b' ' | b'\t')).map_or(0, |p| p + 1);
        let t = &l[..n];
        if t.is_empty() || t[0] == b'#' || t == b"---" || t[0] == b'%' {
            continue;
        }
        if matches!(t[0], b' ' | b'\t' | b'{' | b'[' | b'-' | b'&' | b'*' | b'!') {
            return None;
        }
        return Some(i + 1);
    }
    None
}

/// `nextLineStart` (rule_insecure_commands.go): the offset of the line after the one which ends at `line_end`.
pub fn next_line_start(src: &[u8], line_end: usize) -> Option<usize> {
    let i = src[line_end..].iter().position(|&b| b == b'\n')?;
    let n = line_end + i + 1;
    (n < src.len()).then_some(n)
}

/// `gitCommand` (rule_release_commands.go): the subcommand of a git command and its arguments, skipping the global
/// options (`git -C dir push`). `None` when the command is not git.
pub fn git_command(c: &Command) -> Option<(&str, Vec<&str>)> {
    if c.words.first()?.value != "git" {
        return None;
    }
    let mut rest = &c.words[1..];
    while let Some(w) = rest.first()
        && w.value.starts_with('-')
    {
        let skip = if w.value == "-C" || w.value == "-c" { 2 } else { 1 };
        if skip > rest.len() {
            return None;
        }
        rest = &rest[skip..];
    }
    let (sub, args) = rest.split_first()?;
    Some((sub.value.as_str(), args.iter().map(|w| w.value.as_str()).collect()))
}

/// `sanitizeExpressionsInScript` (rule_shellcheck.go): replaces each `${{ ... }}` with as many underscores. Replacing
/// with spaces sometimes causes a syntax error (`if ${{ contains(xs, s) }}; then`).
pub fn sanitize_expressions_in_script(src: &str) -> String {
    let mut b = String::new();
    let mut src = src;
    while let Some(s) = src.find("${{") {
        let Some(e) = src[s..].find("}}") else { break };
        let e = e + s + 2;
        b.push_str(&src[..s]);
        b.extend(std::iter::repeat_n('_', e - s));
        src = &src[e..];
    }
    b.push_str(src);
    b
}

/// `largerRunnerSizeRe` (rule_runner_label.go): the size suffix that larger runners of GitHub get in their default
/// label: ubuntu-latest-8-cores, windows-2022-16-core, ubuntu-24.04-xl, macos-14-xlarge, ubuntu-24.04-32cpu.
static LARGER_RUNNER_SIZE_RE: LazyLock<Regex> = LazyLock::new(|| {
    Regex::new(r"^(.+)-(?:[0-9]+-cores?|[0-9]+-?x?cpus?|[0-9]+-?vcpus?|[0-9]*xl|x{0,2}large)$").unwrap()
});

/// `largerRunnerCompat` (rule_runner_label.go): the compatibility of a larger runner label, which is a label of a
/// GitHub-hosted runner with a size suffix. The base must be a known label.
pub fn larger_runner_compat(label: &str) -> Option<RunnerOsCompat> {
    let lower = go_to_lower(label);
    let m = LARGER_RUNNER_SIZE_RE.captures(&lower)?;
    default_runner_os_compat(&m[1])
}

/// `untrustedHeadContexts` (untrusted_helpers.go): the contexts that name the code of a pull request or of the run
/// that triggered a workflow_run workflow.
pub const UNTRUSTED_HEAD_CONTEXTS: [&[&str]; 8] = [
    &["github", "head_ref"],
    &["github", "event", "pull_request", "head"],
    &["github", "event", "pull_request", "merge_commit_sha"],
    &["github", "event", "workflow_run", "head_sha"],
    &["github", "event", "workflow_run", "head_branch"],
    &["github", "event", "workflow_run", "head_commit"],
    &["github", "event", "workflow_run", "head_repository"],
    &["github", "event", "workflow_run", "pull_requests"],
];

/// `refsMatchAny` (untrusted_helpers.go): the first reference which reads one of the context paths.
pub fn refs_match_any<'r>(refs: &'r [ExprRef], prefixes: &[&[&str]]) -> Option<&'r ExprRef> {
    refs.iter().find(|r| prefixes.iter().any(|p| ref_covers(&r.chain, p)))
}

/// `untrustedRefs` (untrusted_helpers.go).
pub fn untrusted_refs(refs: &[ExprRef]) -> Option<String> {
    refs_match_any(refs, &UNTRUSTED_HEAD_CONTEXTS).map(ToString::to_string)
}

/// `untrustedValue` (untrusted_helpers.go): the string refers to the head of a pull request or of the triggering run;
/// the description of the reference.
pub fn untrusted_value(value: &str) -> Option<String> {
    if value.contains("refs/pull/") {
        return Some(value.to_string());
    }
    untrusted_refs(&string_expr_refs(value).0)
}

/// `untrustedString` (untrusted_helpers.go): [`untrusted_value`] for a string of the workflow.
pub fn untrusted_string(s: &Str) -> Option<String> {
    if s.value.contains("refs/pull/") {
        return Some(s.value.clone());
    }
    untrusted_refs(&expr_refs(s).0)
}

#[cfg(test)]
mod tests;
