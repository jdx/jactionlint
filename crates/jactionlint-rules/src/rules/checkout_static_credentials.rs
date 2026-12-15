//! The port of rule_checkout_static_credentials.go: actions/checkout given a credential that does not expire.

use jactionlint_core::gofmt::{go_equal_fold, go_quote};
use jactionlint_expr::{ExprNode, visit_expr_node};
use jactionlint_workflow::ast::{Job, Str, go_space};

use crate::pass::{Pass, VisitResult};
use crate::rule::{ActionScope, Rule, RuleBase, RuleFactory};
use crate::rules::triggers_util::{config_or_default, config_rule_enabled};
use crate::support::posture::{flatten_steps, step_action};
use crate::support::sites::{scan_expressions, secret_name_of};

const ID: &str = "checkout-static-credentials";

/// `RuleCheckoutStaticCredentials`: reports actions/checkout steps that are given a credential that does not
/// expire: the "ssh-key" input, or a "token" input written in the workflow. With the "secret-tokens" option it also
/// reports a "token" taken from a secret other than GITHUB_TOKEN. A "token" taken from an expression that is not made
/// only of secrets is not reported, because what it holds is not known.
pub struct RuleCheckoutStaticCredentials {
    base: RuleBase,
}

impl RuleCheckoutStaticCredentials {
    pub fn new() -> RuleCheckoutStaticCredentials {
        RuleCheckoutStaticCredentials {
            base: RuleBase::new(ID, "Checks that actions/checkout is not given a static credential"),
        }
    }
}

impl Default for RuleCheckoutStaticCredentials {
    fn default() -> RuleCheckoutStaticCredentials {
        RuleCheckoutStaticCredentials::new()
    }
}

/// `staticCredentialSource`: where the value of an input gets a static credential from: a literal written in the
/// workflow or secrets. `None` when the value is not (known to be) one, when every secret is allowed, or when
/// secrets are not to be reported (`with_secrets` is false).
fn static_credential_source(v: &Str, allow: &[String], with_secrets: bool) -> Option<String> {
    if !v.contains_expression() {
        return Some("a value written in the workflow".to_string());
    }
    if !with_secrets {
        return None;
    }
    let mut secrets: Vec<String> = Vec::new();
    let mut other = false;
    scan_expressions(v, false, &mut |o| {
        let (mut stat, mut total) = (0, 0);
        visit_expr_node(&o.root, |node: &ExprNode, _, entering| {
            if !entering {
                return;
            }
            if let Some(name) = secret_name_of(node) {
                stat += 1;
                if go_equal_fold(name, "GITHUB_TOKEN") {
                    other = true;
                } else {
                    secrets.push(name.to_string());
                }
                return;
            }
            let ExprNode::Variable { name, .. } = node else { return };
            if go_equal_fold(name, "secrets") {
                total += 1;
            } else {
                other = true; // github.token, steps, inputs, vars...: not known to be static
            }
        });
        if total != stat {
            other = true; // a secret picked by a computed name
        }
    });
    if other || secrets.is_empty() {
        return None;
    }
    secrets
        .iter()
        .find(|name| !allow.iter().any(|a| go_equal_fold(a, name)))
        .map(|name| format!("secret \"{}\"", go_to_upper(name)))
}

/// `strings.ToUpper`: the simple upper case of each character, which Go maps one to one.
fn go_to_upper(s: &str) -> String {
    s.chars()
        .map(|c| {
            let mut u = c.to_uppercase();
            match (u.next(), u.next()) {
                (Some(x), None) => x,
                _ => c,
            }
        })
        .collect()
}

impl Pass for RuleCheckoutStaticCredentials {
    fn visit_job_pre(&mut self, n: &Job) -> VisitResult {
        let cfg = config_or_default(self.base.config());
        let allow = cfg.rule_option_strings(ID, "allow").unwrap_or_default();
        // Unset, secret-tokens follows the pedantic personas: on under the pedantic profile, off otherwise.
        let secret_tokens = cfg.rule_option_bool(ID, "secret-tokens").unwrap_or_else(|| self.base.pedantic(ID));
        for s in flatten_steps(n.steps.as_deref().unwrap_or_default()) {
            let Some((a, r)) = step_action(s) else { continue };
            if !r.is_repo_action("actions/checkout") {
                continue;
            }
            for name in ["ssh-key", "token"] {
                let Some(i) = a.inputs.as_ref().and_then(|m| m.get(name)) else { continue };
                if i.value.value.trim_matches(go_space).is_empty() {
                    continue;
                }
                let Some(src) = static_credential_source(&i.value, &allow, name == "ssh-key" || secret_tokens) else {
                    continue;
                };
                let pos = if i.name.pos.line > 0 { i.name.pos } else { i.value.pos };
                self.base.report_id(
                    ID,
                    pos,
                    format!(
                        "actions/checkout is given {src} as {}. this credential does not expire and can reach more than this job needs, and unless \"persist-credentials: false\" is set it is also left in the git config of the workspace for every later step to read. use the default GITHUB_TOKEN for this repository. to reach other repositories or to push something that starts other workflows, use a short-lived token from a GitHub App (actions/create-github-app-token) or a fine-grained personal access token limited to the repositories it needs, and keep it in a secret of a protected environment",
                        go_quote(name)
                    ),
                );
            }
        }
        Ok(())
    }
}

impl Rule for RuleCheckoutStaticCredentials {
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
    new: |env| {
        if !config_rule_enabled(env.config.as_deref(), ID) {
            return Vec::new();
        }
        vec![Box::new(RuleCheckoutStaticCredentials::new())]
    },
};

#[cfg(test)]
mod tests {
    use std::sync::Arc;

    use super::*;
    use crate::pass::Visitor;

    fn lint(cfg: &str, with: &str) -> Vec<String> {
        let src = format!(
            "on: push\njobs:\n  a:\n    runs-on: ubuntu-latest\n    steps:\n      - uses: actions/checkout@v4\n        with:\n{with}"
        );
        let w = jactionlint_workflow::parse(&src).0.unwrap();
        let mut r = RuleCheckoutStaticCredentials::new();
        r.base.set_config(Arc::new(jactionlint_config::parse_config(cfg.as_bytes()).unwrap()));
        let mut v = Visitor::new();
        v.add_pass(&mut r);
        v.visit(&w).unwrap();
        r.base.take_errs().into_iter().map(|e| format!("{}:{}: {}", e.line, e.column, e.message)).collect()
    }

    #[test]
    fn static_credentials() {
        let default = "rules:\n  checkout-static-credentials: error\n";
        let secrets = "rules:\n  checkout-static-credentials:\n    level: error\n    secret-tokens: true\n    allow: [DEPLOY_KEY]\n";
        let pedantic = "profile: pedantic\n";
        for (cfg, with, want) in [
            (
                default,
                "          ssh-key: ${{ secrets.SSH_KEY }}\n",
                vec!["8:11: actions/checkout is given secret \"SSH_KEY\" a"],
            ),
            (default, "          token: ghp_abc\n", vec!["8:11: actions/checkout is given a value written in "]),
            (default, "          token: ${{ secrets.PAT }}\n", Vec::<&str>::new()),
            (
                pedantic,
                "          token: ${{ secrets.PAT }}\n",
                vec!["8:11: actions/checkout is given secret \"PAT\" as \"t"],
            ),
            (
                secrets,
                "          token: ${{ secrets.pat }}\n",
                vec!["8:11: actions/checkout is given secret \"PAT\" as \"t"],
            ),
            (secrets, "          ssh-key: ${{ secrets.deploy_key }}\n", Vec::<&str>::new()),
            (secrets, "          token: ${{ secrets.PAT || secrets.GITHUB_TOKEN }}\n", Vec::<&str>::new()),
            (secrets, "          token: ${{ secrets[format('{0}', 'x')] }}\n", Vec::<&str>::new()),
            (secrets, "          token: ${{ steps.app.outputs.token }}\n", Vec::<&str>::new()),
            (secrets, "          token: ''\n", Vec::<&str>::new()),
        ] {
            let got = lint(cfg, with);
            assert_eq!(got.len(), want.len(), "{cfg}{with}{got:?}");
            for (g, w) in got.iter().zip(&want) {
                assert!(g.starts_with(w), "{cfg}{with}: {g:?} does not start with {w:?}");
            }
        }
    }
}
