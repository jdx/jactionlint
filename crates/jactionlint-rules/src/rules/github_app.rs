//! The port of rule_github_app.go: GitHub App tokens issued with more access or a longer life than needed.

use jactionlint_workflow::ast::{ExecAction, Step, Workflow, go_space};
use jactionlint_workflow::uses::RefKind;

use crate::pass::{Pass, VisitResult};
use crate::rule::{ActionScope, Rule, RuleBase, RuleFactory};
use crate::rules::cache_poisoning::{major_of, with_comment_version};
use crate::rules::triggers_util::rule_enabled;
use crate::support::posture::{action_input, flatten_steps, is_false_literal, is_true_literal, step_action};

const ID: &str = "github-app";

/// `createGitHubAppTokenAction`: the action which exchanges the credentials of a GitHub App for a short-lived
/// installation token.
const CREATE_GITHUB_APP_TOKEN_ACTION: &str = "actions/create-github-app-token";
/// tibdex/github-app-token (archived): "permissions" and "repositories" are JSON, both default to everything the
/// installation has, and "revoke" is true unless set to false.
const TIBDEX_GITHUB_APP_ACTION: &str = "tibdex/github-app-token";
/// peter-murray/workflow-application-token-action: "permissions" defaults to everything, "organization" picks the
/// installation, there is no list of repositories, and "revoke_token" is false unless set to true.
const PETER_MURRAY_GITHUB_APP_ACTION: &str = "peter-murray/workflow-application-token-action";

/// `orgOnlyPermissions`: the permission inputs which affect the organization and not the repositories. A token that
/// has these and nothing else needs no list of repositories (zizmor#2219).
const ORG_ONLY_PERMISSIONS: &[&str] = &[
    "permission-custom-properties-for-organizations",
    "permission-enterprise-custom-properties-for-organizations",
    "permission-members",
    "permission-organization-administration",
    "permission-organization-announcement-banners",
    "permission-organization-copilot-seat-management",
    "permission-organization-custom-org-roles",
    "permission-organization-custom-properties",
    "permission-organization-custom-roles",
    "permission-organization-events",
    "permission-organization-hooks",
    "permission-organization-packages",
    "permission-organization-personal-access-token-requests",
    "permission-organization-personal-access-tokens",
    "permission-organization-plan",
    "permission-organization-projects",
    "permission-organization-secrets",
    "permission-organization-self-hosted-runners",
    "permission-organization-user-blocking",
];

/// `RuleGitHubApp`: reports the ways of using actions/create-github-app-token that issue a token which is more
/// powerful or lives longer than the job needs (skip-token-revoke, owner without repositories, no permission-*
/// input), and the same with their own inputs for tibdex/github-app-token and
/// peter-murray/workflow-application-token-action.
///
/// v2 checks the steps in `VisitStep`; the port checks them in the same order when it visits the workflow, whose
/// comments give the versions of the actions pinned to a commit.
pub struct RuleGitHubApp {
    base: RuleBase,
}

impl RuleGitHubApp {
    pub fn new() -> RuleGitHubApp {
        RuleGitHubApp {
            base: RuleBase::new(
                ID,
                "Checks the use of actions/create-github-app-token for tokens which live longer or can do more than needed",
            ),
        }
    }

    fn input_pos(a: &ExecAction, name: &str) -> jactionlint_workflow::ast::Pos {
        a.inputs.as_ref().and_then(|m| m.get(name)).map(|i| i.value.pos).unwrap_or_default()
    }

    fn uses_pos(a: &ExecAction) -> jactionlint_workflow::ast::Pos {
        a.uses.as_ref().map(|u| u.pos).unwrap_or_default()
    }

    fn input_names(a: &ExecAction) -> impl Iterator<Item = &String> {
        a.inputs.iter().flat_map(|m| m.keys())
    }

    fn visit_step(&mut self, wf: &Workflow, n: &Step) {
        let Some((a, r)) = step_action(n) else { return };
        if r.is_repo_action(TIBDEX_GITHUB_APP_ACTION) {
            // The version 1 of the action has "repository" (the current one by default) and no "repositories", no
            // "revoke"
            let v = with_comment_version(wf, a, &r);
            let major = major_of(&v);
            let unknown = major.is_none() && v.ref_kind == RefKind::FullSha;
            self.check_tibdex(a, major.is_some_and(|m| m < 2), unknown);
            return;
        }
        if r.is_repo_action(PETER_MURRAY_GITHUB_APP_ACTION) {
            let v = with_comment_version(wf, a, &r);
            let major = major_of(&v);
            let unknown = major.is_none() && v.ref_kind == RefKind::FullSha;
            self.check_peter_murray(a, major, unknown);
            return;
        }
        if !r.is_repo_action(CREATE_GITHUB_APP_TOKEN_ACTION) {
            return;
        }

        if action_input(a, "skip-token-revoke").is_some_and(is_true_literal) {
            self.base.report_id(ID, Self::input_pos(a, "skip-token-revoke"), "\"skip-token-revoke: true\" keeps the GitHub App token valid after the job ends. remove it so that the token is revoked in the post step");
        }

        if a.inputs_unknown() {
            return; // the inputs may have what is missing
        }
        let has_owner = action_input(a, "owner").is_some();
        let repos = action_input(a, "repositories");
        if has_owner && repos.is_none_or(str::is_empty) && !org_only(a) {
            self.base.report_id(ID, Self::input_pos(a, "owner"), "\"owner\" without \"repositories\" issues a token with access to every repository of the owner where the app is installed. list the repositories the token is for in \"repositories\"");
        }

        if !Self::input_names(a).any(|n| n.starts_with("permission-")) {
            self.base.report_id(ID, Self::uses_pos(a), "no \"permission-*\" input is set, so the token gets every permission granted to the GitHub App. request only what the job needs, for instance \"permission-contents: read\"");
        }
    }

    /// `checkTibdex`: the version 1 has "permissions" and "repository" and no "repositories" and no "revoke"; the
    /// version 2 has them. A commit whose version is not known may be of either, so what is not in both is not checked
    /// for it.
    fn check_tibdex(&mut self, a: &ExecAction, v1: bool, unknown: bool) {
        let skip = v1 || unknown; // "revoke" and "repositories" are not in the version 1, and not known to be in the commit
        if !skip && action_input(a, "revoke").is_some_and(is_false_literal) {
            self.base.report_id(ID, Self::input_pos(a, "revoke"), "\"revoke: false\" keeps the GitHub App token valid after the job ends. remove it so that the token is revoked in the post step");
        }
        if a.inputs_unknown() {
            return; // the inputs may have what is missing
        }
        if !skip && action_input(a, "repositories").is_none_or(|v| v.trim_matches(go_space).is_empty()) {
            self.base.report_id(ID, Self::uses_pos(a), "no \"repositories\" input is set, so the token has access to every repository that the installation of the GitHub App can access. list the repositories the token is for, as a JSON array of their names without the owner, like '[\"repo\"]'");
        }
        if action_input(a, "permissions").is_none_or(|v| v.trim_matches(go_space).is_empty()) {
            self.base.report_id(ID, Self::uses_pos(a), "no \"permissions\" input is set, so the token gets every permission granted to the GitHub App. request only what the job needs, as JSON like '{\"contents\": \"read\"}'");
        }
    }

    /// `checkPeterMurray`: the "revoke_token" input and the post step that revokes the token are in the version 3
    /// and later; the versions 1 and 2 have neither.
    fn check_peter_murray(&mut self, a: &ExecAction, major: Option<i64>, unknown: bool) {
        if major.is_some_and(|m| m < 3) {
            // no input can fix this: the versions 1 and 2 ignore "revoke_token" and have no post step
            self.base.report_id(ID, Self::uses_pos(a), "the GitHub App token is not revoked at the end of the job: the versions 1 and 2 of the action have no \"revoke_token\" input and no post step. use the version 3 or later and set \"revoke_token: true\" so that the token is revoked in the post step");
        } else {
            let mut msg = "the GitHub App token is not revoked at the end of the job: \"revoke_token\" is false unless it is set to true. set \"revoke_token: true\" so that the token is revoked in the post step".to_string();
            if unknown {
                msg += " (an input of the version 3 and later, the earlier versions cannot revoke the token: note the version in a comment after the commit)";
            }
            // An explicit false is reported whatever else the inputs hold, like "revoke: false" of tibdex's action
            if action_input(a, "revoke_token").is_some_and(is_false_literal) {
                self.base.report_id(ID, Self::input_pos(a, "revoke_token"), msg.clone());
            }
            if !a.inputs_unknown()
                && action_input(a, "revoke_token").is_none_or(|v| v.trim_matches(go_space).is_empty())
            {
                self.base.report_id(ID, Self::uses_pos(a), msg);
            }
        }
        if a.inputs_unknown() {
            return; // the inputs may have what is missing
        }
        if action_input(a, "permissions").is_none_or(|v| v.trim_matches(go_space).is_empty()) {
            self.base.report_id(ID, Self::uses_pos(a), "no \"permissions\" input is set, so the token gets every permission granted to the GitHub App. request only what the job needs, for instance \"permissions: contents:read\"");
        }
    }
}

impl Default for RuleGitHubApp {
    fn default() -> RuleGitHubApp {
        RuleGitHubApp::new()
    }
}

/// `orgOnly`: the step asks for permissions and all of them are organization permissions.
fn org_only(a: &ExecAction) -> bool {
    let mut n = 0;
    for name in RuleGitHubApp::input_names(a) {
        if !name.starts_with("permission-") {
            continue;
        }
        if !ORG_ONLY_PERMISSIONS.contains(&name.as_str()) {
            return false;
        }
        n += 1;
    }
    n > 0 // without permissions the token has everything the app was granted
}

impl Pass for RuleGitHubApp {
    fn visit_workflow_pre(&mut self, n: &Workflow) -> VisitResult {
        if !rule_enabled(&self.base, ID) {
            return Ok(());
        }
        for j in n.jobs.iter().flat_map(|m| m.values()) {
            for s in flatten_steps(j.steps.as_deref().unwrap_or_default()) {
                self.visit_step(n, s);
            }
        }
        Ok(())
    }
}

impl Rule for RuleGitHubApp {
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
    new: |_env| vec![Box::new(RuleGitHubApp::new())],
};

#[cfg(test)]
mod tests {
    //! The tests of rule_github_app_more_test.go and rule_github_app_versions_test.go.

    use super::*;
    use crate::pass::Visitor;

    fn lint(src: &str) -> Vec<String> {
        let w = jactionlint_workflow::parse(src).0.unwrap();
        let mut r = RuleGitHubApp::new();
        let mut v = Visitor::new();
        v.add_pass(&mut r);
        v.visit(&w).unwrap();
        r.base.take_errs().into_iter().map(|e| e.message).collect()
    }

    fn step(uses: &str, with: &str) -> String {
        let mut s = format!("on: push\njobs:\n  a:\n    runs-on: ubuntu-latest\n    steps:\n      - uses: {uses}\n");
        if !with.is_empty() {
            s += &format!("        with:\n{with}");
        }
        s
    }

    #[test]
    fn create_github_app_token() {
        const A: &str = "actions/create-github-app-token@v2";
        let cases: &[(&str, &[&str])] = &[
            ("          app-id: 1\n", &["no \"permission-*\" input"]),
            ("          permission-contents: read\n", &[]),
            (
                "          permission-contents: read\n          skip-token-revoke: true\n",
                &["\"skip-token-revoke: true\" keeps"],
            ),
            ("          permission-contents: read\n          owner: o\n", &["\"owner\" without \"repositories\""]),
            ("          permission-contents: read\n          owner: o\n          repositories: r\n", &[]),
            ("          permission-members: read\n          owner: o\n", &[]),
            ("          ${{ insert }}: ${{ fromJSON(vars.W) }}\n", &[]),
        ];
        for (with, want) in cases {
            let got = lint(&step(A, with));
            assert_eq!(got.len(), want.len(), "{with}: {got:?}");
            for w in *want {
                assert!(got.iter().any(|g| g.contains(w)), "{with}: want {w:?} in {got:?}");
            }
        }
    }

    #[test]
    fn other_actions() {
        const TIB: &str = "tibdex/github-app-token@v2";
        const PM: &str = "peter-murray/workflow-application-token-action@v4";
        let cases: &[(&str, String, &[&str])] = &[
            (
                "tibdex with nothing",
                step(TIB, "          app_id: 1\n          private_key: x\n"),
                &["no \"repositories\" input", "no \"permissions\" input"],
            ),
            (
                "tibdex with both",
                step(
                    TIB,
                    "          app_id: 1\n          private_key: x\n          repositories: '[\"o/r\"]'\n          permissions: '{\"contents\": \"read\"}'\n",
                ),
                &[],
            ),
            (
                "tibdex that does not revoke",
                step(
                    TIB,
                    "          repositories: '[\"o/r\"]'\n          permissions: '{\"contents\": \"read\"}'\n          revoke: false\n",
                ),
                &["\"revoke: false\" keeps the GitHub App token valid"],
            ),
            (
                "tibdex that revokes",
                step(
                    TIB,
                    "          repositories: '[\"o/r\"]'\n          permissions: '{\"contents\": \"read\"}'\n          revoke: true\n",
                ),
                &[],
            ),
            (
                "tibdex with an expression as the inputs",
                step(TIB, "          ${{ insert }}: ${{ fromJSON(vars.W) }}\n"),
                &[],
            ),
            (
                "tibdex with the permissions in an expression",
                step(TIB, "          repositories: ${{ vars.R }}\n          permissions: ${{ vars.P }}\n"),
                &[],
            ),
            (
                "peter-murray with nothing",
                step(PM, "          application_id: 1\n          application_private_key: x\n"),
                &["the GitHub App token is not revoked", "no \"permissions\" input"],
            ),
            (
                "peter-murray with everything",
                step(PM, "          permissions: contents:read\n          revoke_token: true\n"),
                &[],
            ),
            (
                "peter-murray with revoke_token false",
                step(PM, "          permissions: contents:read\n          revoke_token: false\n"),
                &["the GitHub App token is not revoked"],
            ),
            (
                "peter-murray with an expression",
                step(PM, "          permissions: contents:read\n          revoke_token: ${{ vars.REVOKE }}\n"),
                &[],
            ),
            (
                "peter-murray with an organization",
                step(
                    PM,
                    "          permissions: contents:read\n          revoke_token: true\n          organization: o\n",
                ),
                &[],
            ),
            ("another action", step("actions/checkout@v4", ""), &[]),
        ];
        for (name, src, want) in cases {
            let got = lint(src);
            assert_eq!(got.len(), want.len(), "{name}: {got:?}");
            for w in *want {
                assert!(got.iter().any(|g| g.contains(w)), "{name}: want {w:?} in {got:?}");
            }
        }
    }

    #[test]
    fn versioned_advice() {
        const SHA: &str = "3beb63f4bd073e61482598c45c71c1019b59b73a";
        let lint_with = |uses: &str, with: &str| {
            lint(&format!(
                "on: push\njobs:\n  a:\n    runs-on: ubuntu-latest\n    steps:\n      - uses: {uses}\n        with:\n{with}"
            ))
        };
        const TIB_WITH: &str = "          app_id: 1\n          private_key: x\n          permissions: '{\"contents\": \"read\"}'\n          revoke: false\n";
        const PM_WITH: &str =
            "          application_id: 1\n          application_private_key: x\n          permissions: contents:read\n";

        assert!(lint_with(&format!("tibdex/github-app-token@{SHA}"), TIB_WITH).is_empty());
        let got = lint_with("tibdex/github-app-token@v2", TIB_WITH).join("\n");
        assert!(got.contains("\"revoke: false\"") && got.contains("no \"repositories\" input"), "{got}");
        let got = lint_with("tibdex/github-app-token@v2", "          permissions: '{}'\n").join("\n");
        assert!(got.contains("'[\"repo\"]'") && !got.contains("owner/repo"), "{got}");

        let pm = "peter-murray/workflow-application-token-action";
        let cases = [
            ("version 1", format!("{pm}@v1"), PM_WITH.to_string(), "versions 1 and 2 of the action have no"),
            (
                "version 2 with revoke_token",
                format!("{pm}@v2"),
                format!("{PM_WITH}          revoke_token: true\n"),
                "versions 1 and 2 of the action have no",
            ),
            (
                "commit of version 2",
                format!("{pm}@{SHA} # v2.0.0"),
                PM_WITH.to_string(),
                "versions 1 and 2 of the action have no",
            ),
            ("version 3", format!("{pm}@v3"), PM_WITH.to_string(), "set \"revoke_token: true\" so that"),
            ("version 3 which revokes", format!("{pm}@v3"), format!("{PM_WITH}          revoke_token: true\n"), ""),
            (
                "commit of unknown version",
                format!("{pm}@{SHA}"),
                PM_WITH.to_string(),
                "the earlier versions cannot revoke the token",
            ),
            ("branch", format!("{pm}@main"), PM_WITH.to_string(), "set \"revoke_token: true\" so that"),
        ];
        for (name, uses, with, want) in cases {
            let got: Vec<String> = lint_with(&uses, &with).into_iter().filter(|m| m.contains("not revoked")).collect();
            if want.is_empty() {
                assert!(got.is_empty(), "{name}: {got:?}");
                continue;
            }
            assert!(got.len() == 1 && got[0].contains(want), "{name}: want {want:?}, got {got:?}");
        }
    }
}
