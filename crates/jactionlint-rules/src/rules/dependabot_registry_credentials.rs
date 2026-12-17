//! The port of rule_dependabot_registry_credentials.go: the registries of a Dependabot configuration do not hold their
//! credentials in plain text.
//!
//! Dependabot reads a secret from the "Dependabot secrets" of the repository when a value is written as
//! `${{secrets.NAME}}`. A literal "password", "token", "key" or "auth-key" is a credential committed to the repository.
//! It is the counterpart of hardcoded-container-credentials for dependabot.yml.
//! <https://docs.github.com/en/code-security/dependabot/working-with-dependabot/dependabot-options-reference#registries-->

use jactionlint_core::gofmt::go_quote;
use jactionlint_dependabot::Dependabot;
use jactionlint_dependabot::ast::DependabotRegistry;
use jactionlint_workflow::ast::Str;

use crate::dependabot::{DependabotPass, DependabotRule, DependabotRuleFactory};
use crate::pass::VisitResult;
use crate::rule::RuleBase;
use crate::support::helpers::rule_enabled;

/// The rule ID.
pub const ID: &str = "hardcoded-registry-credentials";

/// `RuleDependabotRegistryCredentials`.
pub struct RuleDependabotRegistryCredentials {
    base: RuleBase,
}

impl RuleDependabotRegistryCredentials {
    /// `NewRuleDependabotRegistryCredentials`.
    pub fn new() -> RuleDependabotRegistryCredentials {
        RuleDependabotRegistryCredentials {
            base: RuleBase::new(
                ID,
                "Checks that the registries of dependabot.yml do not hold their credentials in plain text",
            ),
        }
    }

    fn check_field(&mut self, reg: &DependabotRegistry, key: &str, v: Option<&Str>) {
        let Some(v) = v else { return };
        if !is_literal(&v.value) {
            return;
        }
        // The message does not repeat the value.
        let m = format!(
            "{} of registry {} is written in plain text. store it as a Dependabot secret and write ${{{{secrets.NAME}}}} instead, and rotate the credential because it is in the history of the repository",
            go_quote(key),
            go_quote(&reg.name.value)
        );
        self.base.report_id(ID, v.pos, m);
    }

    /// `checkURL`: a password in the user information of the URL (`https://user:password@host/`).
    fn check_url(&mut self, reg: &DependabotRegistry) {
        let Some(url) = &reg.url else { return };
        if !url_has_password(&url.value) {
            return;
        }
        let m = format!(
            "\"url\" of registry {} has a password in plain text. remove it from the URL, set \"username\" and \"password\" with ${{{{secrets.NAME}}}} instead, and rotate the credential because it is in the history of the repository",
            go_quote(&reg.name.value)
        );
        self.base.report_id(ID, url.pos, m);
    }
}

impl Default for RuleDependabotRegistryCredentials {
    fn default() -> RuleDependabotRegistryCredentials {
        RuleDependabotRegistryCredentials::new()
    }
}

/// `dependabotIsLiteral`: whether a credential value is neither empty nor a reference to a Dependabot secret. Any value
/// which has an expression (`${{secrets.NAME}}` is the form Dependabot knows) is left alone: it is not a credential
/// written in plain text, whether or not Dependabot accepts the expression.
pub fn is_literal(v: &str) -> bool {
    let v = v.trim();
    !v.is_empty() && !v.contains("${{")
}

/// `dependabotURLHasPassword`: whether the URL has user information with a non-empty password that is not an
/// expression. A URL without a scheme has none.
pub fn url_has_password(u: &str) -> bool {
    let Some((_, rest)) = u.split_once("://") else { return false };
    let rest = match rest.find(['/', '?', '#']) {
        Some(i) => &rest[..i],
        None => rest,
    };
    let Some(at) = rest.rfind('@') else { return false };
    match rest[..at].split_once(':') {
        Some((_, pass)) => is_literal(pass),
        None => false,
    }
}

impl DependabotPass for RuleDependabotRegistryCredentials {
    fn visit_dependabot_pre(&mut self, d: &Dependabot) -> VisitResult {
        for reg in &d.registries {
            // The username is not a secret (the options reference writes a literal one in its example), neither are
            // the other settings: organization, repo, tenant-id, client-id, public-key-fingerprint, and so on.
            self.check_field(reg, "password", reg.password.as_ref());
            self.check_field(reg, "token", reg.token.as_ref());
            self.check_field(reg, "key", reg.key.as_ref());
            for s in &reg.settings {
                if s.key.value == "auth-key" {
                    // hex-repository
                    self.check_field(reg, "auth-key", Some(&s.value));
                }
            }
            self.check_url(reg);
        }
        Ok(())
    }
}

impl DependabotRule for RuleDependabotRegistryCredentials {
    fn base(&self) -> &RuleBase {
        &self.base
    }
    fn base_mut(&mut self) -> &mut RuleBase {
        &mut self.base
    }
}

pub static FACTORY: DependabotRuleFactory = DependabotRuleFactory {
    name: ID,
    ids: &[ID],
    new: |ctx| {
        if !rule_enabled(ctx.config.as_deref(), ID) {
            return None;
        }
        Some(Box::new(RuleDependabotRegistryCredentials::new()))
    },
};

#[cfg(test)]
mod tests {
    use super::*;

    /// `TestDependabotIsLiteral`.
    #[test]
    fn literal() {
        for (v, want) in [
            ("", false),
            ("  ", false),
            ("x", true),
            (" x ", true),
            ("${{secrets.X}}", false),
            ("${{ secrets.X }}", false),
            ("prefix-${{secrets.X}}", false),
            ("$X", true),
            ("{{secrets.X}}", true),
        ] {
            assert_eq!(is_literal(v), want, "{v:?}");
        }
    }

    #[test]
    fn password_in_url() {
        assert!(url_has_password("https://u:hunter2@example.com/r"));
        assert!(url_has_password("https://u:hunter2@example.com/r?a=b@c"));
        assert!(!url_has_password("https://u:@example.com/r"));
        assert!(!url_has_password("https://example.com/@scope:name"));
        assert!(!url_has_password("u:p@registry.example.com"));
        assert!(!url_has_password("https://u:${{secrets.PW}}@example.com/r"));
    }
}
