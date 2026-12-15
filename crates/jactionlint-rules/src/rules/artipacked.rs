//! The port of rule_artipacked.go: `actions/checkout` steps which leave the GITHUB_TOKEN in the git config of the
//! workspace, where anything which later copies the workspace (an artifact upload) publishes it (the "ArtiPACKED"
//! attack). An explicit `persist-credentials: true` is a decision that the credential is needed and is not reported.
//!
//! The fix adds `persist-credentials: false` ([`fix`], which fail-fast-action-inputs shares). It is safe only when no
//! later step of the job runs git commands that talk to a remote or uses a known pushing action; otherwise the job may
//! be relying on the credential and the fix is unsafe ([`needs_persisted_credentials`]). Scripts which push without
//! showing a git command in the workflow cannot be seen, so run the workflow after applying the fix.

pub(crate) mod fix;

use std::sync::OnceLock;

use jactionlint_config::Config;
use jactionlint_config::ignores::is_statically_false;
use jactionlint_workflow::ast::{Exec, ExecAction, ExecRun, Job, Step, Workflow};
use jactionlint_workflow::comments::CommentIndex;
use jactionlint_workflow::uses::{RefKind, UsesRef};
use regex::Regex;

use crate::pass::{Pass, VisitResult};
use crate::rule::{ActionScope, Rule, RuleBase, RuleFactory};
use crate::support::popular::comment_version;
use crate::support::posture::{action_input, flatten_steps, step_action};
use crate::support::run_context::analyze_script;

/// `gitCredentialUseRegex`: a command of a `run:` script that talks to a git remote or creates history, which is
/// what persisted checkout credentials are for.
fn git_credential_use_re() -> &'static Regex {
    static RE: OnceLock<Regex> = OnceLock::new();
    RE.get_or_init(|| {
        Regex::new(r"(?m)(?-u:\b)git(?-u:\b)[^\n]*(?-u:\b)(push|pull|fetch|clone|remote|submodule|lfs|ls-remote|commit|tag)(?-u:\b)")
            .unwrap()
    })
}

/// `gitPushRe`: a git command that pushes.
fn git_push_re() -> &'static Regex {
    static RE: OnceLock<Regex> = OnceLock::new();
    RE.get_or_init(|| Regex::new(r"(?m)(?-u:\b)git(?-u:\b)[^\n]*(?-u:\b)push(?-u:\b)").unwrap())
}

/// `checkoutV1Re`: the refs of the first major version of actions/checkout.
fn checkout_v1_re() -> &'static Regex {
    static RE: OnceLock<Regex> = OnceLock::new();
    RE.get_or_init(|| Regex::new(r"^v?1(\.[0-9]+)*$").unwrap())
}

/// `checkoutV6Re`: the refs of actions/checkout from the sixth major version on.
fn checkout_v6_re() -> &'static Regex {
    static RE: OnceLock<Regex> = OnceLock::new();
    RE.get_or_init(|| Regex::new(r"^v?([6-9]|[1-9][0-9]+)(\.[0-9]+)*$").unwrap())
}

/// `gitPushingActions`: actions which push to the repository and rely on the credentials that actions/checkout
/// leaves in the git config unless they are given a token of their own.
const GIT_PUSHING_ACTIONS: &[&str] = &[
    "stefanzweifel/git-auto-commit-action",
    "endbug/add-and-commit",
    "peter-evans/create-pull-request",
    "ad-m/github-push-action",
    "jamesives/github-pages-deploy-action",
    "peaceiris/actions-gh-pages",
    "crazy-max/ghaction-github-pages",
    "googleapis/release-please-action",
    "marcoieni/release-plz-action",
    "actions-js/push",
    "github-actions-x/commit",
    "cpina/github-action-push-to-another-repository",
];

/// The step runs one of [`GIT_PUSHING_ACTIONS`].
fn is_pushing_action(e: &ExecAction) -> bool {
    let Some(u) = &e.uses else { return false };
    let name = jactionlint_core::gofmt::go_to_lower(&UsesRef::parse(&u.value).canonical_name());
    GIT_PUSHING_ACTIONS.iter().any(|p| name == *p || name.starts_with(&format!("{p}/")))
}

/// `pushesWithCredentials`: one of the steps pushes with the credential of the checkout: a `git push` in a script or
/// an action that pushes. Another remote operation is not told from a push with a credential of its own, so only
/// the push counts.
fn pushes_with_credentials(steps: &[&Step]) -> bool {
    uses_credentials(steps, git_push_re())
}

/// `needsPersistedCredentials`: the steps may rely on the credential that actions/checkout persisted. It decides
/// whether the fix is safe.
pub fn needs_persisted_credentials(steps: &[&Step]) -> bool {
    uses_credentials(steps, git_credential_use_re())
}

fn uses_credentials(steps: &[&Step], re: &Regex) -> bool {
    for s in steps {
        if is_statically_false(s.if_.as_ref()) {
            continue; // a step that never runs pushes and relies on nothing
        }
        match &s.exec {
            Some(Exec::Run(e)) if script_runs(e, re) => return true,
            Some(Exec::Action(e)) if is_pushing_action(e) => return true,
            _ => {}
        }
    }
    false
}

/// `printingCommands`: commands which only show their arguments: `echo "run git push by hand"` pushes nothing.
const PRINTING_COMMANDS: &[&str] = &["echo", "printf"];

/// `scriptRuns`: the script of a step runs a command that matches the regular expression. A bash or sh script is
/// split into commands first, so that a comment, a message printed with echo and the text of a heredoc do not count.
/// A script which is not bash or sh, or does not parse, is matched as a whole: whatever cannot be told counts as
/// running the command.
pub fn script_runs(e: &ExecRun, re: &Regex) -> bool {
    let Some(run) = &e.run else { return false };
    let shell = e.shell.as_ref().map_or("", |s| s.value.as_str());
    if (shell.is_empty() || shell == "bash" || shell == "sh")
        && let Ok(s) = analyze_script(run, shell)
    {
        return s.commands.iter().any(|c| {
            if PRINTING_COMMANDS.contains(&c.name.as_str()) {
                return false;
            }
            let raw: Vec<&str> = c.words.iter().map(|w| w.raw.as_str()).collect();
            re.is_match(&raw.join(" "))
        });
    }
    re.is_match(&run.value)
}

/// `uploadsWorkspace`: a step uploads an artifact of the whole workspace (or its parent), which publishes the git
/// config of the checkout with the credential in it.
fn uploads_workspace(steps: &[&Step]) -> bool {
    steps.iter().any(|s| {
        let Some((a, r)) = step_action(s) else { return false };
        if !r.is_repo_action("actions/upload-artifact") {
            return false;
        }
        let Some(path) = action_input(a, "path") else { return false };
        path.split(['\n', ' '])
            .filter(|p| !p.is_empty())
            .any(|p| matches!(p, "." | "./" | ".." | "../") || p.contains("github.workspace"))
    })
}

/// `stepSuffixFlags`: for the position i, whether some step from i on pushes with the credential of the checkout
/// (`pushes`) or may rely on it (`needs`). The vectors have one more element than there are steps.
struct StepSuffixFlags {
    pushes: Vec<bool>,
    needs: Vec<bool>,
}

fn suffix_flags(steps: &[&Step]) -> StepSuffixFlags {
    let n = steps.len();
    let mut f = StepSuffixFlags { pushes: vec![false; n + 1], needs: vec![false; n + 1] };
    for i in (0..n).rev() {
        let one = &steps[i..i + 1];
        f.pushes[i] = f.pushes[i + 1] || pushes_with_credentials(one);
        f.needs[i] = f.needs[i + 1] || needs_persisted_credentials(one);
    }
    f
}

/// Whether the rule is enabled in the configuration, the default one without a configuration.
fn rule_enabled(cfg: Option<&Config>, id: &str) -> bool {
    static DEFAULT: OnceLock<Config> = OnceLock::new();
    cfg.unwrap_or_else(|| DEFAULT.get_or_init(Config::default)).rule_enabled(id)
}

/// `RuleArtipacked`.
pub struct RuleArtipacked {
    base: RuleBase,
    /// The comments of the workflow, for the version comment of `uses:`.
    comments: CommentIndex,
    fixer: fix::InputFixer,
}

/// `artipackedNoFix`: the reason for a checkout whose YAML the fix does not edit.
const NO_FIX_REASON: &str =
    "the step is not written in a way the fix can edit exactly, add persist-credentials: false under with: by hand";

impl RuleArtipacked {
    /// `NewRuleArtipacked`. The source of the file is needed to attach fixes. It can be `None`, in which case findings
    /// carry no fix.
    pub fn new(src: Option<&[u8]>) -> RuleArtipacked {
        RuleArtipacked {
            base: RuleBase::new(
                "artipacked",
                "Checks that actions/checkout does not persist the GITHUB_TOKEN credential in the git config",
            ),
            comments: CommentIndex::default(),
            fixer: fix::InputFixer::new(src, NO_FIX_REASON),
        }
    }

    /// `pinnedTo`: the checkout is pinned to a commit and the version comment after it names a version that matches
    /// the regular expression: `actions/checkout@<sha> # v1`.
    fn pinned_to(&self, a: &ExecAction, r: &UsesRef, re: &Regex) -> bool {
        if r.ref_kind != RefKind::FullSha {
            return false;
        }
        let Some(c) = a.uses.as_ref().and_then(|u| self.comments.inline(u.pos.line)) else { return false };
        comment_version(&c.text).is_some_and(|v| re.is_match(&v))
    }
}

impl Pass for RuleArtipacked {
    fn visit_workflow_pre(&mut self, n: &Workflow) -> VisitResult {
        self.comments = n.comments.clone();
        Ok(())
    }

    fn visit_job_pre(&mut self, n: &Job) -> VisitResult {
        if !rule_enabled(self.base.config(), "artipacked") {
            return Ok(());
        }
        let steps = flatten_steps(n.steps.as_deref().unwrap_or_default());
        let mut suffix: Option<StepSuffixFlags> = None;
        let mut uploads = false;
        for (i, s) in steps.iter().enumerate() {
            let Some((a, r)) = step_action(s) else { continue };
            if !r.is_repo_action("actions/checkout") {
                continue;
            }
            if action_input(a, "persist-credentials").is_some() || a.inputs_unknown() {
                // false is the fix, true is a decision that the credential is needed, and an expression cannot be
                // judged: neither can a "with:" which is an expression
                continue;
            }
            if checkout_v1_re().is_match(&r.reference) || self.pinned_to(a, &r, checkout_v1_re()) {
                // actions/checkout@v1 has no such input and always leaves the credential (zizmor#1098)
                continue;
            }
            if checkout_v6_re().is_match(&r.reference) || self.pinned_to(a, &r, checkout_v6_re()) {
                // From v6 on the checkout keeps the credential in a file under $RUNNER_TEMP, which the git config
                // only includes, so an upload of the workspace no longer publishes it
                continue;
            }
            let f = suffix.get_or_insert_with(|| {
                // Whether some later step pushes or relies on the credential, for each position: a job with many
                // checkouts must not scan its steps for each of them
                uploads = uploads_workspace(&steps);
                suffix_flags(&steps)
            });
            if f.pushes[i + 1] && !uploads {
                // A later step pushes with the credential the checkout left and nothing uploads the workspace, so
                // there is nothing to leak (zizmor#1043)
                continue;
            }
            let Some(uses) = &a.uses else { continue };
            let unsafe_ = f.needs[i + 1];
            self.fixer.report(
                &mut self.base,
                "artipacked",
                uses.pos,
                "actions/checkout leaves the GITHUB_TOKEN in the git config of the workspace, where a later step such as an artifact upload can publish it. set \"persist-credentials: false\" under \"with:\" unless a later step needs to push".to_string(),
                a,
                ("persist-credentials", "false"),
                "Set persist-credentials: false".to_string(),
                unsafe_,
            );
        }
        Ok(())
    }

    /// Verifies the fixes: the file must still be YAML with persist-credentials: false in the same step.
    fn visit_workflow_post(&mut self, _n: &Workflow) -> VisitResult {
        self.fixer.verify(&mut self.base);
        Ok(())
    }
}

impl Rule for RuleArtipacked {
    fn base(&self) -> &RuleBase {
        &self.base
    }
    fn base_mut(&mut self) -> &mut RuleBase {
        &mut self.base
    }
}

/// The factory of the rule, which `rule::PORTED` lists.
pub static FACTORY: RuleFactory = RuleFactory {
    name: "artipacked",
    ids: &["artipacked"],
    action: ActionScope::Applies,
    action_except: &[],
    new: |env| vec![Box::new(RuleArtipacked::new(Some(env.src)))],
};

#[cfg(test)]
mod tests;
