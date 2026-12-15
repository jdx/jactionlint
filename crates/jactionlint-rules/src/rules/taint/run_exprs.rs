//! The helpers the rules of the run-script batch share to judge the `${{ }}` expressions and environment variables
//! that end up in a script (rule_run_exprs.go). `chainRoot`, `usesOfStep` and `inputValue` are
//! [`chain_root`](crate::support::helpers::chain_root), [`step_action`](crate::support::posture::step_action) and
//! [`action_input`](crate::support::posture::action_input).

use std::collections::HashSet;

use jactionlint_core::gofmt::{go_equal_fold, go_to_lower};
use jactionlint_expr::{
    ExprLexer, ExprNode, ExprParser, UntrustedInputChecker, builtin_untrusted_inputs, visit_expr_node,
};

use super::trim_space;
use crate::support::helpers::chain_root;

/// `exprsIn`: the inner text of every `${{ }}` expression in the string, in order. String literals inside an
/// expression may contain `}}`.
pub fn exprs_in(s: &str) -> Vec<String> {
    let mut out = Vec::new();
    let mut i = 0;
    while i < s.len() {
        let Some(j) = s[i..].find("${{") else { break };
        let start = i + j + 3;
        let Some(end) = expr_close(s, start) else { break };
        out.push(trim_space(&s[start..end]).to_string());
        i = end + 2;
    }
    out
}

/// `exprClose`: the offset of the `}}` that closes an expression whose body starts at i.
pub fn expr_close(s: &str, mut i: usize) -> Option<usize> {
    let b = s.as_bytes();
    while i < b.len() {
        if b[i] == b'\'' {
            i += 1;
            while i < b.len() {
                if b[i] == b'\'' {
                    if i + 1 < b.len() && b[i + 1] == b'\'' {
                        i += 2;
                        continue;
                    }
                    break;
                }
                i += 1;
            }
            i += 1;
        } else if b[i..].starts_with(b"}}") {
            return Some(i);
        } else {
            i += 1;
        }
    }
    None
}

/// `parseExprText`: parses the inner text of an expression. `None` when the text does not parse.
pub fn parse_expr_text(text: &str) -> Option<ExprNode> {
    let src = format!("{text}}}}}");
    ExprParser::new().parse(&mut ExprLexer::new(&src)).ok()
}

/// `exprReadsUntrustedInput`: the expression reads an input that an outsider controls, such as the title of an
/// issue or the name of the branch of a pull request.
pub fn expr_reads_untrusted_input(text: &str) -> bool {
    parse_expr_text(text).is_some_and(|n| node_reads_untrusted_input(&n))
}

/// `nodeReadsUntrustedInput`: [`expr_reads_untrusted_input`] for a parsed expression.
pub fn node_reads_untrusted_input(n: &ExprNode) -> bool {
    let mut u = UntrustedInputChecker::new(builtin_untrusted_inputs().clone());
    u.init();
    visit_expr_node(n, |node, _, entering| {
        if entering {
            u.on_visit_node_enter(node);
        } else {
            u.on_visit_node_leave(node);
        }
    });
    u.on_visit_end();
    !u.errs().is_empty()
}

/// `exprReadsContext`: the expression reads a property of the context with the name (case insensitive), like
/// `inputs.version` or `inputs['version']` for "inputs".
pub fn expr_reads_context(text: &str, context: &str) -> bool {
    let Some(n) = parse_expr_text(text) else { return false };
    let mut found = false;
    visit_expr_node(&n, |node, _, entering| {
        if let ExprNode::Variable { name, .. } = node
            && entering
            && go_equal_fold(name, context)
        {
            found = true;
        }
    });
    found
}

/// `trustedPaths`: the properties of contexts whose value the author of the workflow or GitHub decides, or whose
/// format an outsider cannot shape (a commit SHA, a number). Writing them somewhere is not a finding by itself.
const TRUSTED_PATHS: &[&str] = &[
    "github.sha",
    "github.repository",
    "github.repository_owner",
    "github.repository_id",
    "github.repository_owner_id",
    "github.run_id",
    "github.run_number",
    "github.run_attempt",
    "github.action_path",
    "github.event_name",
    "github.server_url",
    "github.api_url",
    "github.graphql_url",
    "github.job",
    "github.retention_days",
    "github.workflow_sha",
    "github.event.number",
    "github.event.pull_request.number",
    "github.event.pull_request.head.sha",
    "github.event.pull_request.base.sha",
    "github.event.workflow_run.id",
    "github.event.workflow_run.head_sha",
    // timestamps and counters that GitHub sets
    "github.event.workflow_run.run_started_at",
    "github.event.workflow_run.created_at",
    "github.event.workflow_run.updated_at",
    "github.event.workflow_run.run_number",
    "github.event.workflow_run.run_attempt",
    "github.event.pull_request.created_at",
    "github.event.pull_request.updated_at",
    "github.event.pull_request.id",
];

/// `trustedContexts`: the contexts that are trusted as a whole.
const TRUSTED_CONTEXTS: &[&str] = &["runner", "matrix", "strategy", "vars", "secrets", "job"];

/// `chainPath`: the dotted path of a chain of property accesses on a context ("github.event.number"), or `None` when
/// the node is anything else.
pub fn chain_path(n: &ExprNode) -> Option<String> {
    match n {
        ExprNode::Variable { name, .. } => Some(go_to_lower(name)),
        ExprNode::ObjectDeref { receiver, property } => {
            Some(format!("{}.{}", chain_path(receiver)?, go_to_lower(property)))
        }
        _ => None,
    }
}

/// `exprIsTrusted`: every value the expression reads is trusted: it only reads the contexts of `trustedContexts` and
/// the paths of `trustedPaths` (or nothing at all).
pub fn expr_is_trusted(text: &str) -> bool {
    let Some(n) = parse_expr_text(text) else { return false };
    let mut covered: HashSet<*const ExprNode> = HashSet::new();
    visit_expr_node(&n, |node, _, entering| {
        if !entering {
            return;
        }
        if let ExprNode::ObjectDeref { .. } = node
            && chain_path(node).is_some_and(|p| TRUSTED_PATHS.contains(&p.as_str()))
            && let Some(v) = chain_root(node)
        {
            covered.insert(v as *const ExprNode);
        }
    });
    let mut trusted = true;
    visit_expr_node(&n, |node, _, entering| {
        if let ExprNode::Variable { name, .. } = node
            && entering
            && !covered.contains(&(node as *const ExprNode))
            && !TRUSTED_CONTEXTS.contains(&go_to_lower(name).as_str())
        {
            trusted = false;
        }
    });
    trusted
}

/// `dataKind`: how much is known about a value that is written somewhere. The order is the order of
/// [`Data::worse`].
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Default)]
pub enum DataKind {
    /// A value fixed by the workflow author.
    #[default]
    Literal,
    /// A value that is computed at run time from sources that are not known to be trusted.
    Unknown,
    /// A value that is known to come from an outsider.
    Untrusted,
}

/// `data`: the judgement of a value, with the input that made it untrusted for messages.
#[derive(Debug, Clone, PartialEq, Eq, Default)]
pub struct Data {
    pub kind: DataKind,
    /// The untrusted expression, "" unless kind is [`DataKind::Untrusted`].
    pub input: String,
    /// The environment variable the untrusted input went through, "" when it is used directly.
    pub via: String,
    /// The input is not an expression but the command of the script that printed the text (see script_taint.go);
    /// `multiline` says whether that text can hold a line break.
    pub cmd: bool,
    pub multiline: bool,
}

impl Data {
    /// A judgement of the kind with no input.
    pub fn of(kind: DataKind) -> Data {
        Data { kind, ..Default::default() }
    }

    /// An untrusted expression.
    pub fn untrusted(input: impl Into<String>) -> Data {
        Data { kind: DataKind::Untrusted, input: input.into(), ..Default::default() }
    }

    pub fn is_untrusted(&self) -> bool {
        self.kind == DataKind::Untrusted
    }

    /// `mayHaveNewline`: the untrusted text can hold a line break.
    pub fn may_have_newline(&self) -> bool {
        if self.cmd {
            return self.multiline;
        }
        super::flow::expr_may_have_newline(&self.input)
    }

    /// `worse`: the judgement that knows less of the two, the first of two alike.
    pub fn worse(self, o: Data) -> Data {
        if o.kind > self.kind { o } else { self }
    }
}

/// `judgeExprs`: judges the expressions of a value.
pub fn judge_exprs<S: AsRef<str>>(exprs: &[S]) -> Data {
    let mut d = Data::of(DataKind::Literal);
    for e in exprs {
        let e = e.as_ref();
        if expr_reads_untrusted_input(e) {
            return Data::untrusted(e);
        }
        if !expr_is_trusted(e) {
            d = d.worse(Data::of(DataKind::Unknown));
        }
    }
    d
}

/// `runnerProvidedVars`: the variables that the runner sets to values nobody can influence from the outside.
/// GITHUB_WORKSPACE is left out on purpose: when a pull request is checked out, its files are in there.
pub const RUNNER_PROVIDED_VARS: &[&str] = &[
    "HOME",
    "RUNNER_TEMP",
    "RUNNER_TOOL_CACHE",
    "RUNNER_OS",
    "RUNNER_ARCH",
    "RUNNER_NAME",
    "GITHUB_ACTION_PATH",
    "GITHUB_RUN_ID",
    "GITHUB_RUN_NUMBER",
    "GITHUB_RUN_ATTEMPT",
    "GITHUB_REPOSITORY",
    "GITHUB_REPOSITORY_OWNER",
    "GITHUB_SERVER_URL",
    "GITHUB_API_URL",
    "GITHUB_SHA",
    "GITHUB_JOB",
    "GITHUB_EVENT_NAME",
];
