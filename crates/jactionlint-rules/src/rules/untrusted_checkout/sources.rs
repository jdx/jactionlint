//! The sources of a ref (untrusted_checkout_sources.go). Whether the code that a checkout gets can change after a gate
//! is decided from the list of the values that make up the ref, not from the text that describes it: each value is
//! one source with a kind, and the ref is mutable when any of them is not a commit.

use std::sync::LazyLock;

use jactionlint_core::gofmt::go_to_lower;
use regex::Regex;

use super::Preds;
use super::callers::inputs_read;
use super::flow::names_pull_ref;
use crate::support::helpers::UNTRUSTED_HEAD_CONTEXTS;
use crate::support::refs::{ref_covers, string_expr_refs};

/// `refKind`: what a source is.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum RefKind {
    /// A commit (`head.sha`, `merge_commit_sha`, an output that ends in sha): it cannot change.
    Commit,
    /// A branch of the pull request (`head.ref`, `github.head_ref`, `head_branch`, `refs/heads/...`).
    Branch,
    /// The ref or the number of a pull request (`refs/pull/N/head`, `gh pr checkout`, `pull/N/head`).
    PullRef,
    /// A value that names the pull request and that is not known to be a commit (an input of a dispatch).
    Other,
}

/// `refSource`: one value that makes up a ref.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct RefSource {
    pub kind: RefKind,
    pub text: String,
}

impl RefSource {
    fn new(kind: RefKind, text: impl Into<String>) -> RefSource {
        RefSource { kind, text: text.into() }
    }
}

/// `sourcesMutable`: the ref can change after a gate: any source that is not a commit. A ref without a known source
/// is not.
pub fn sources_mutable(sources: &[RefSource]) -> bool {
    sources.iter().any(|s| s.kind != RefKind::Commit)
}

static RE_GH_PR_CHECKOUT: LazyLock<Regex> =
    LazyLock::new(|| Regex::new(r"(?i)(?-u:\b)gh[\t\n\f\r ]+pr[\t\n\f\r ]+checkout(?-u:\b)").unwrap());
static RE_CONTEXT_TOKEN: LazyLock<Regex> =
    LazyLock::new(|| Regex::new(r"[A-Za-z_][0-9A-Za-z_-]*(?:\.[0-9A-Za-z_*-]+)+").unwrap());

/// `sourcesOfText`: the sources that a ref or a command makes: the literal refs of a pull request and of a branch
/// (also inside an expression: `format('refs/pull/{0}/head', ...)`), `gh pr checkout`, and each context that names an
/// untrusted value (a context of the head of a pull request, or the output of a step), by the kind of its last name.
pub fn sources_of_text(text: &str) -> Vec<RefSource> {
    let mut out = Vec::new();
    if names_pull_ref(text) || RE_GH_PR_CHECKOUT.is_match(text) {
        out.push(RefSource::new(RefKind::PullRef, text));
    }
    if text.contains("refs/heads/") {
        out.push(RefSource::new(RefKind::Branch, text));
    }
    let mut chains: Vec<Vec<String>> = string_expr_refs(text).0.into_iter().map(|r| r.chain).collect();
    if chains.is_empty() && !text.contains("${{") {
        // a description of a command: the contexts in it are plain words
        for tok in RE_CONTEXT_TOKEN.find_iter(text) {
            chains.push(go_to_lower(tok.as_str()).split('.').map(str::to_string).collect());
        }
    }
    for chain in chains {
        if let Some(k) = source_kind_of_chain(&chain) {
            out.push(RefSource::new(k, chain.join(".")));
        }
    }
    out
}

/// `sourceKindOfChain`: classifies a context that names an untrusted value: a commit when it ends in sha (or is the
/// id of the head commit), a branch when its name has ref or branch in it. A context that is not untrusted, and a
/// name that says nothing, is not a source.
fn source_kind_of_chain(chain: &[String]) -> Option<RefKind> {
    let last = chain.last()?;
    if !UNTRUSTED_HEAD_CONTEXTS.iter().any(|p| ref_covers(chain, p)) && !chain.iter().any(|s| s == "outputs") {
        return None;
    }
    if last.ends_with("sha") || (last == "id" && chain.iter().any(|s| s.contains("commit"))) {
        return Some(RefKind::Commit);
    }
    if last.contains("ref") || last.contains("branch") {
        return Some(RefKind::Branch);
    }
    None
}

static RE_INPUT_TOKEN: LazyLock<Regex> = LazyLock::new(|| Regex::new(r"(?i)(?-u:\b)inputs\.([0-9A-Za-z_-]+)").unwrap());

impl Preds {
    /// `sourcesOfDescription`: the sources of a checkout by a command, whose description names what it checks out:
    /// the sources of the text, and for each input of the callee that the description reads, the sources of what
    /// every caller passes (the description itself names the first caller only).
    pub fn sources_of_description(&self, what: &str) -> Vec<RefSource> {
        let mut out = sources_of_text(what);
        for m in RE_INPUT_TOKEN.captures_iter(what) {
            let name = go_to_lower(&m[1]);
            self.input_sources(&name, &mut out);
        }
        out
    }

    /// `refSourcesOfValue`: the sources of the value of a `ref:`: the ones of the text of the value (with the inputs
    /// of a composite action replaced by the values of the call), and for each input of the callee that it reads, the
    /// sources of the value that each caller passes. An input of a dispatch that names the pull request is a source
    /// that is not known to be a commit.
    pub fn ref_sources_of_value(&self, value: &str, subst: Option<&dyn Fn(&str) -> String>) -> Vec<RefSource> {
        let v = subst.map_or_else(|| value.to_string(), |f| f(value));
        let mut out = sources_of_text(&v);
        for name in inputs_read(&v) {
            self.input_sources(&name, &mut out);
        }
        out
    }

    fn input_sources(&self, name: &str, out: &mut Vec<RefSource>) {
        if let Some(input) = self.input_taint.get(name) {
            for src in &input.sources {
                out.extend(sources_of_text(src));
            }
        } else if self.dispatch.iter().any(|d| d == name) {
            out.push(RefSource::new(RefKind::Other, format!("inputs.{name}")));
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn sources() {
        let kinds = |t: &str| sources_of_text(t).into_iter().map(|s| (s.kind, s.text)).collect::<Vec<_>>();
        assert_eq!(
            kinds("${{ github.event.pull_request.head.sha }}"),
            [(RefKind::Commit, "github.event.pull_request.head.sha".to_string())]
        );
        assert_eq!(kinds("${{ github.head_ref }}"), [(RefKind::Branch, "github.head_ref".to_string())]);
        assert_eq!(kinds("refs/pull/1/head"), [(RefKind::PullRef, "refs/pull/1/head".to_string())]);
        assert_eq!(kinds("gh pr checkout"), [(RefKind::PullRef, "gh pr checkout".to_string())]);
        assert_eq!(
            kinds("github.event.pull_request.head.ref by x"),
            [(RefKind::Branch, "github.event.pull_request.head.ref".to_string())]
        );
        assert_eq!(
            kinds("${{ steps.x.outputs.head_sha }}"),
            [(RefKind::Commit, "steps.x.outputs.head_sha".to_string())]
        );
        assert!(kinds("${{ github.sha }}").is_empty());
        assert!(sources_mutable(&sources_of_text("refs/heads/${{ github.head_ref }}")));
        assert!(!sources_mutable(&sources_of_text("${{ github.event.workflow_run.head_sha }}")));
    }

    #[test]
    fn mutable_sources_of_text() {
        // TestSourcesOfText: the kind of a ref is judged from the list of the values that make it up
        let tests = [
            ("${{ github.event.pull_request.head.ref }}", true),
            ("${{ github.event.pull_request.head.sha }}", false),
            ("${{ github.head_ref }}", true),
            ("${{ github.event.pull_request.head.sha || github.head_ref }}", true),
            ("${{ github.event.pull_request.head.sha || github.event.pull_request.merge_commit_sha }}", false),
            ("${{ github.event.pull_request.head.sha || format('refs/pull/{0}/head', github.event.number) }}", true),
            ("${{ github.event.pull_request.head.sha || 'refs/heads/main' }}", true),
            (
                "${{ github.event.number > 1 && github.event.pull_request.head.sha || github.event.pull_request.head.ref }}",
                true,
            ),
            ("refs/pull/${{ github.event.number }}/head", true),
            ("${{ steps.pr.outputs.head_sha }}", false),
            ("${{ steps.o.outputs.sourceHeadBranch }}", true),
            ("${{ steps.o.outputs.sourceHeadSha }}", false),
            ("${{ github.event.workflow_run.head_commit.id }}", false),
            ("${{ github.event.workflow_run.head_branch }}", true),
            ("${{ github.ref }}", false),
            ("gh pr checkout 5", true),
            ("github.event.pull_request.head.sha", false),
            ("github.event.pull_request.head.ref", true),
            ("git fetch origin pull/5/head", true),
            ("${{ inputs.head_sha }}", false),
        ];
        for (text, want) in tests {
            assert_eq!(sources_mutable(&sources_of_text(text)), want, "{text}");
        }
    }
}
