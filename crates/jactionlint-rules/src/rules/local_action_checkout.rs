//! The port of rule_local_action_checkout.go: a local action (`uses: ./path`) used before any step of the job
//! checks out the repository, so that the action is not on the runner yet.

use std::collections::HashSet;
use std::sync::LazyLock;

use jactionlint_core::gofmt::{go_equal_fold, go_quote, go_to_lower};
use jactionlint_workflow::ast::{Exec, ExecAction, Job, Step};
use jactionlint_workflow::uses::UsesRef;
use regex::Regex;

use crate::pass::{Pass, VisitResult};
use crate::rule::{ActionScope, Rule, RuleBase, RuleEnv, RuleFactory};
use crate::rules::unpinned_images::config_or_default;
use crate::support::github::github_repository_of;

const ID: &str = "local-action-checkout";

/// `checkoutCommandRegex`: a shell command which fetches or prepares a working tree of a repository. Go's `\b` and
/// `\s` are ASCII.
static CHECKOUT_COMMAND_RE: LazyLock<Regex> = LazyLock::new(|| {
    Regex::new(
        r"(?m)(?-u:\b)git(?-u:\b)[^\n]*(?-u:\b)(clone|init|fetch|pull|checkout|worktree|submodule)(?-u:\b)|(?-u:\b)gh[\t\n\f\r ]+(repo[\t\n\f\r ]+clone|pr[\t\n\f\r ]+checkout)(?-u:\b)",
    )
    .unwrap()
});

/// `extractCommandRegex`: the commands which unpack files into the workspace.
static EXTRACT_COMMAND_RE: LazyLock<Regex> =
    LazyLock::new(|| Regex::new(r"(?m)(?-u:\b)(tar|unzip|7z|7za|gunzip|unxz|rsync)(?-u:\b)").unwrap());

/// `RuleLocalActionCheckout`.
pub struct RuleLocalActionCheckout {
    base: RuleBase,
    /// The "owner/repo" of the repository, lower case, "" when it is not known.
    repo: String,
    checked_out: bool,
    /// An earlier step may have put files in the workspace by other means than a checkout (an artifact, an archive
    /// which was extracted).
    populated: bool,
    reported: bool,
    /// The steps already checked as a part of the enclosing `parallel` group, by their address in the tree.
    handled: HashSet<usize>,
}

impl Default for RuleLocalActionCheckout {
    fn default() -> Self {
        Self::new()
    }
}

impl RuleLocalActionCheckout {
    pub fn new() -> RuleLocalActionCheckout {
        RuleLocalActionCheckout {
            base: RuleBase::new(
                ID,
                "Checks that a local action is not used before checking out the repository (opt-in)",
            ),
            repo: String::new(),
            checked_out: false,
            populated: false,
            reported: false,
            handled: HashSet::new(),
        }
    }

    /// `checkStep`: checks the step and returns whether it checks out the repository. `checked_out` is whether the
    /// repository was checked out before the step starts. The steps of a `parallel` group see the state at the
    /// start of the group.
    fn check_step(&mut self, n: &Step, checked_out: bool) -> bool {
        match &n.exec {
            Some(Exec::Run(e)) => e.run.as_ref().is_some_and(|r| CHECKOUT_COMMAND_RE.is_match(&r.value)),
            Some(Exec::Action(e)) => {
                let Some(uses) = &e.uses else { return false };
                let spec = &uses.value;
                // "$/path" is resolved by the runner without a checkout so it is not subject to this check
                if spec.starts_with("./") {
                    // An action outside of ".github/" can come from an artifact or an archive which an earlier step
                    // unpacked, which is not a checkout
                    if self.populated && !spec.starts_with("./.github/") {
                        return false;
                    }
                    if !checked_out && !self.reported {
                        self.reported = true;
                        self.base.report_id(
                            ID,
                            uses.pos,
                            format!(
                                "local action {} is used before any checkout step in this job. the repository is not on the runner yet so the action cannot be found. add \"actions/checkout\" before this step or use \"$/\" syntax. this is reported because the \"local-action-checkout\" rule is enabled",
                                go_quote(spec)
                            ),
                        );
                    }
                    return false;
                }
                is_checkout_action_spec_in(spec, &self.repo) || has_checkout_inputs(e)
            }
            Some(Exec::Parallel(e)) => {
                let mut any = false;
                for c in e.steps.iter().flatten() {
                    self.handled.insert(c as *const Step as usize);
                    if self.check_step(c, checked_out) {
                        any = true;
                    }
                }
                any
            }
            _ => false,
        }
    }
}

/// `stepPopulatesWorkspace`: the step may put files in the workspace without a checkout: it downloads an artifact
/// or unpacks an archive. A `parallel` group does when one of its steps does; the files are there after the group.
/// Unlike v2, which looks at the group step only and so reports a local action after a download in a group.
fn step_populates_workspace(n: &Step) -> bool {
    match &n.exec {
        Some(Exec::Parallel(e)) => e.steps.iter().flatten().any(step_populates_workspace),
        Some(Exec::Run(e)) => e.run.as_ref().is_some_and(|r| EXTRACT_COMMAND_RE.is_match(&r.value)),
        Some(Exec::Action(e)) => e
            .uses
            .as_ref()
            .is_some_and(|u| go_to_lower(&UsesRef::parse(&u.value).canonical_name()) == "actions/download-artifact"),
        _ => false,
    }
}

/// `isCheckoutActionSpec`: the `uses:` value looks like an action which checks out a repository, such as
/// "actions/checkout@v4": any action whose name contains "checkout", in the owner, the repository or the path. A
/// local action is never one, because it needs the checkout itself.
pub fn is_checkout_action_spec(spec: &str) -> bool {
    is_checkout_action_spec_in(spec, "")
}

/// `isCheckoutActionSpecIn`: [`is_checkout_action_spec`] for a workflow of the repository ("owner/repo", lower case,
/// or "" when it is not known). A composite action of the repository itself, `uses:
/// owner/repo/.github/actions/prep@main`, is a wrapper which may check the repository out whatever its name is.
pub fn is_checkout_action_spec_in(spec: &str, repo: &str) -> bool {
    if spec.starts_with("docker://") || spec.starts_with('.') || spec.starts_with("$/") {
        return false;
    }
    let s = spec.split_once('@').map_or(spec, |(s, _)| s);
    let parts: Vec<&str> = s.splitn(3, '/').collect();
    if parts.len() < 2 {
        return false;
    }
    if !repo.is_empty()
        && parts.len() == 3
        && go_equal_fold(&format!("{}/{}", parts[0], parts[1]), repo)
        && parts[2].starts_with(".github/actions/")
    {
        return true;
    }
    go_to_lower(s).contains("checkout")
}

/// `checkoutInputs`: the inputs of actions/checkout which a wrapper with another name passes on.
const CHECKOUT_INPUTS: &[&str] = &[
    "fetch-depth",
    "persist-credentials",
    "submodules",
    "sparse-checkout",
    "sparse-checkout-cone-mode",
    "lfs",
    "fetch-tags",
    "set-safe-directory",
];

/// `hasCheckoutInputs`: a remote action configured like a checkout.
fn has_checkout_inputs(e: &ExecAction) -> bool {
    let Some(uses) = &e.uses else { return false };
    let spec = &uses.value;
    if spec.starts_with("docker://") || spec.starts_with('.') || spec.starts_with("$/") {
        return false;
    }
    let Some(inputs) = &e.inputs else { return false };
    CHECKOUT_INPUTS.iter().any(|n| inputs.contains_key(*n))
}

impl Pass for RuleLocalActionCheckout {
    fn visit_job_pre(&mut self, _n: &Job) -> VisitResult {
        self.checked_out = false;
        self.populated = false;
        self.reported = false;
        self.handled.clear();
        Ok(())
    }

    fn visit_step(&mut self, n: &Step) -> VisitResult {
        if self.handled.contains(&(n as *const Step as usize)) {
            // Already checked as a part of the enclosing `parallel` group
            return Ok(());
        }
        if self.checked_out || self.reported {
            return Ok(());
        }
        if !config_or_default(self.base.config()).rule_enabled(ID) {
            return Ok(());
        }
        if self.check_step(n, false) {
            self.checked_out = true;
        }
        if step_populates_workspace(n) {
            self.populated = true;
        }
        Ok(())
    }
}

impl Rule for RuleLocalActionCheckout {
    fn base(&self) -> &RuleBase {
        &self.base
    }
    fn base_mut(&mut self) -> &mut RuleBase {
        &mut self.base
    }
}

fn new_rules(env: &mut RuleEnv<'_>) -> Vec<Box<dyn Rule>> {
    let mut r = RuleLocalActionCheckout::new();
    if let Some(root) = env.project_root {
        r.repo = github_repository_of(root);
    }
    vec![Box::new(r)]
}

/// The factory of the rule, which `rule::PORTED` lists.
pub static FACTORY: RuleFactory =
    RuleFactory { name: ID, ids: &[ID], action: ActionScope::NotApplicable, action_except: &[], new: new_rules };

#[cfg(test)]
mod tests {
    use std::sync::Arc;

    use super::*;
    use crate::pass::Visitor;

    fn lint(cfg: &str, src: &str) -> Vec<(usize, String)> {
        let (w, errs) = jactionlint_workflow::parse(src);
        assert!(errs.is_empty(), "{errs:?}");
        let mut r = RuleLocalActionCheckout::new();
        if !cfg.is_empty() {
            r.base.set_config(Arc::new(jactionlint_config::parse_config(cfg.as_bytes()).unwrap()));
        }
        let mut v = Visitor::new();
        v.add_pass(&mut r);
        v.visit(&w.unwrap()).unwrap();
        r.base.take_errs().into_iter().map(|e| (e.line, e.message)).collect()
    }

    /// `TestRuleLocalActionCheckoutEnabledByDefaultAndCanBeTurnedOff`.
    #[test]
    fn enabled_by_default_and_can_be_turned_off() {
        let src = std::fs::read_to_string(format!(
            "{}/../../testdata/examples/local_action_before_checkout.yaml",
            env!("CARGO_MANIFEST_DIR")
        ))
        .unwrap();
        assert!(!lint("", &src).is_empty(), "the rule must be enabled by the default profile");
        assert!(lint("rules:\n  local-action-checkout: off\n", &src).is_empty());
    }

    #[test]
    fn parse_config() {
        let c = jactionlint_config::parse_config(b"rules:\n  local-action-checkout: error\n").unwrap();
        assert!(c.rule_enabled(ID));
        let c = jactionlint_config::parse_config(b"require-checkout-before-local-action: true\n").unwrap();
        assert!(c.rule_enabled(ID));
    }

    /// `TestIsCheckoutActionSpec`.
    #[test]
    fn checkout_action_spec() {
        for (spec, want) in [
            ("actions/checkout@v4", true),
            ("Actions/Checkout/sub@main", true),
            ("foo/lfs-checkout@abc", true),
            ("actions/setup-node@v4", false),
            ("docker://checkout:latest", false),
            ("checkout", false),
            ("./checkout", false),
            ("owner/repo/checkout@v1", true),
            ("pytorch/pytorch/.github/actions/checkout-pytorch@main", true),
            ("owner/repo/.github/actions/setup@v1", false),
        ] {
            assert_eq!(is_checkout_action_spec(spec), want, "{spec}");
        }
        assert!(is_checkout_action_spec_in("Owner/Repo/.github/actions/setup@v1", "owner/repo"));
    }

    #[test]
    fn steps() {
        const HEAD: &str = "on: push\njobs:\n  a:\n    runs-on: ubuntu-latest\n    steps:\n";
        for (name, steps, want) in [
            ("before checkout", "      - uses: ./.github/actions/x\n      - uses: ./.github/actions/y\n", vec![6]),
            ("after checkout", "      - uses: actions/checkout@v4\n      - uses: ./x\n", vec![]),
            ("after git clone", "      - run: git clone https://x\n      - uses: ./x\n", vec![]),
            ("self repository", "      - uses: $/x\n", vec![]),
            (
                "a wrapper with checkout inputs",
                "      - uses: o/prep@v1\n        with:\n          fetch-depth: 0\n      - uses: ./x\n",
                vec![],
            ),
            (
                "after an artifact, outside .github",
                "      - uses: actions/download-artifact@v4\n      - uses: ./x\n",
                vec![],
            ),
            ("after an archive, in .github", "      - run: tar xf a.tgz\n      - uses: ./.github/actions/x\n", vec![7]),
            (
                "a checkout in the same parallel group",
                "      - parallel:\n          - uses: actions/checkout@v4\n          - uses: ./x\n      - uses: ./y\n",
                vec![8],
            ),
            (
                "after an artifact in an earlier parallel group",
                "      - parallel:\n          - uses: actions/download-artifact@v4\n          - run: echo\n      - uses: ./x\n",
                vec![],
            ),
            (
                "after an archive in an earlier parallel group",
                "      - parallel:\n          - run: echo\n          - run: tar xf a.tgz\n      - uses: ./x\n",
                vec![],
            ),
            (
                "an artifact in the same parallel group",
                "      - parallel:\n          - uses: actions/download-artifact@v4\n          - uses: ./x\n",
                vec![8],
            ),
            (
                "a checkout in an earlier parallel group",
                "      - parallel:\n          - uses: actions/checkout@v4\n          - run: echo\n      - uses: ./y\n",
                vec![],
            ),
        ] {
            let lines: Vec<usize> = lint("", &format!("{HEAD}{steps}")).into_iter().map(|e| e.0).collect();
            assert_eq!(lines, want, "{name}");
        }
    }
}
