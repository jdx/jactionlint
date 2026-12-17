//! The port of action_permissions.go: what well-known actions need from the GITHUB_TOKEN. insufficient-permissions
//! reads it to report a job whose explicit `permissions:` are too narrow for a step, and the fix of
//! missing-permissions (step 11) to write the permissions of a job.
//!
//! Every entry was written from the documentation of the action itself, which is its `source`. An entry says only
//! what the documentation says the token must be able to do, read as "at least these scopes". A step whose
//! configuration the entry cannot judge (an input that is an expression, another token) has no need.

use std::sync::LazyLock;

use jactionlint_core::gofmt::{go_equal_fold, go_to_lower};
use jactionlint_workflow::ast::{Env, Exec, ExecAction, Job, Step, go_space};
use regex::Regex;

use crate::rules::permissions::{LEVEL_READ, LEVEL_WRITE, permission_level_name};
use crate::support::posture::{action_input, flatten_steps, is_false_literal, is_true_literal};
use crate::support::run_context::RunContext;

/// `permNeed`: a scope of the GITHUB_TOKEN at a level.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct PermNeed {
    pub scope: &'static str,
    pub level: u8,
}

impl std::fmt::Display for PermNeed {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(f, "{}: {}", self.scope, permission_level_name(self.level))
    }
}

/// `permNeeds`: what one step needs from the token.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct PermNeeds {
    /// The scopes the job must grant, each at the level or above.
    pub all: Vec<PermNeed>,
    /// The scopes of which the job must grant at least one.
    pub any: Vec<PermNeed>,
    /// The documentation lists these scopes as everything the step needs: they are the minimal permissions of a job,
    /// which the fix of missing-permissions writes.
    pub exact: bool,
    /// The need is reported only with the option pedantic of the rule: it holds in some repositories only.
    pub pedantic: bool,
}

/// `actionStep`: a step which runs an action, with the context the entries need. `ctx` and `job` are `None` where v2
/// has no context (the checkouts which `checkoutTrail` observes).
pub struct ActionStep<'a> {
    pub step: &'a Step,
    pub act: &'a ExecAction,
    pub ctx: Option<&'a RunContext>,
    pub job: Option<&'a Job>,
}

impl ActionStep<'_> {
    /// `set`: the input is given with a value.
    pub fn set(&self, name: &str) -> bool {
        action_input(self.act, name).is_some_and(|v| !v.is_empty())
    }

    /// `literal`: the value of the input when it is written out: `None` for an input which is not given and for one
    /// with an expression.
    pub fn literal(&self, name: &str) -> Option<&str> {
        let i = self.act.inputs.as_ref()?.get(&go_to_lower(name))?;
        if i.value.contains_expression() {
            return None;
        }
        Some(i.value.value.trim_matches(go_space))
    }

    /// `flagMayBeOn`: a boolean input may be true: a literal true, or a value which cannot be told. A literal false
    /// and an input which is not given or is empty are off.
    pub fn flag_may_be_on(&self, name: &str) -> bool {
        let Some(i) = self.act.inputs.as_ref().and_then(|m| m.get(&go_to_lower(name))) else { return false };
        let v = i.value.value.trim_matches(go_space);
        !(v.is_empty() || (!i.value.contains_expression() && is_false_literal(v)))
    }

    /// `anyFlagMayBeOn`.
    pub fn any_flag_may_be_on(&self, names: &[&str]) -> bool {
        names.iter().any(|n| self.flag_may_be_on(n))
    }

    /// `tokenIsGitHubToken`: the token of the action is the GITHUB_TOKEN of the job: the input is not given, or it is
    /// `${{ secrets.GITHUB_TOKEN }}` or `${{ github.token }}`.
    pub fn token_is_github_token(&self, input: &str) -> bool {
        match self.act.inputs.as_ref().and_then(|m| m.get(&go_to_lower(input))) {
            None => true,
            Some(i) => is_github_token_value(&i.value.value),
        }
    }

    /// `envTokenIsGitHubToken`: the environment variable of the step is not set to another credential.
    pub fn env_token_is_github_token(&self, name: &str) -> bool {
        let Some(ctx) = self.ctx else { return false };
        if env_is_dynamic(ctx, self.step) {
            return false; // an env: which is an expression or has an insert key may set it to another credential
        }
        match ctx.env_value(self.step, name) {
            None => true,
            Some(v) => is_github_token_value(&v.value),
        }
    }

    /// `runContext.jobMentions` for the job of the step.
    pub fn job_mentions(&self, words: &[&str]) -> bool {
        self.ctx.is_some_and(|c| job_mentions(c, self.job, words))
    }
}

/// `githubTokenValueRe`. Go's `\s` is ASCII.
static GITHUB_TOKEN_VALUE_RE: LazyLock<Regex> = LazyLock::new(|| {
    Regex::new(r"(?i)^\$\{\{[\t\n\f\r ]*(secrets\.github_token|github\.token)[\t\n\f\r ]*\}\}$").unwrap()
});

/// `isGitHubTokenValue`: the value is the GITHUB_TOKEN of the job as an expression.
pub fn is_github_token_value(v: &str) -> bool {
    GITHUB_TOKEN_VALUE_RE.is_match(v.trim_matches(go_space))
}

/// `envIsDynamic`: a variable may be set by an env: which the file does not show: the environment of the step, the
/// job or the workflow is an expression or has an `${{ insert }}` key.
pub fn env_is_dynamic(ctx: &RunContext, step: &Step) -> bool {
    [step.env.as_ref(), ctx.job_env(), ctx.workflow_env()].into_iter().flatten().any(Env::dynamic)
}

/// `jobMentions`: the text of the job, its steps and the environment of the workflow has one of the words (lower
/// case): an input, an environment variable or a script.
pub fn job_mentions(ctx: &RunContext, job: Option<&Job>, words: &[&str]) -> bool {
    let has = |s: &str| {
        // The input of actions/checkout which keeps the token is not a sign that the job sets up its own credentials
        let s = go_to_lower(s).replace("persist-credentials", "");
        words.iter().any(|w| s.contains(w))
    };
    let env_has = |e: Option<&Env>| {
        let Some(e) = e else { return false };
        if e.expression.is_some() {
            return true; // a whole mapping from an expression is not known
        }
        e.vars.iter().flatten().any(|(k, v)| has(k) || has(&v.value.value))
    };
    if env_has(ctx.workflow_env()) || env_has(ctx.job_env()) {
        return true;
    }
    let Some(job) = job else { return false };
    for s in flatten_steps(job.steps.as_deref().unwrap_or_default()) {
        if env_has(s.env.as_ref()) {
            return true;
        }
        match &s.exec {
            Some(Exec::Run(e)) if e.run.as_ref().is_some_and(|r| has(&r.value)) => return true,
            Some(Exec::Action(e)) if e.inputs.iter().flatten().any(|(k, i)| has(k) || has(&i.value.value)) => {
                return true;
            }
            _ => {}
        }
    }
    false
}

/// `writes`.
pub fn writes(scopes: &[&'static str]) -> Vec<PermNeed> {
    scopes.iter().map(|s| PermNeed { scope: s, level: LEVEL_WRITE }).collect()
}

/// `actionPermission`: the entry of an action in the table: the documentation it comes from, and what a step needs.
pub struct ActionPermission {
    pub name: &'static str,
    pub source: &'static str,
    pub needs: fn(&ActionStep<'_>) -> PermNeeds,
}

/// `githubTokenNeeds`: an action which uses the token of the input for what the scopes say, unless it is given another
/// token.
fn github_token_needs(s: &ActionStep<'_>, input: &str, exact: bool, scopes: &[&'static str]) -> PermNeeds {
    if !s.token_is_github_token(input) {
        return PermNeeds::default();
    }
    PermNeeds { all: writes(scopes), exact, ..Default::default() }
}

/// `attestNeeds`: "id-token: write" is the OIDC token of the signing certificate and does not depend on the input
/// github-token, which only carries the "attestations: write" that persists the attestation.
fn attest_needs(s: &ActionStep<'_>) -> PermNeeds {
    if !s.token_is_github_token("github-token") {
        return PermNeeds { all: writes(&["id-token"]), ..Default::default() };
    }
    PermNeeds { all: writes(&["id-token", "attestations"]), ..Default::default() }
}

/// `anyTokenNeeds`: an action which works with one of the scopes.
fn any_token_needs(s: &ActionStep<'_>, input: &str, scopes: &[&'static str]) -> PermNeeds {
    if !s.token_is_github_token(input) {
        return PermNeeds::default();
    }
    PermNeeds { any: writes(scopes), ..Default::default() }
}

fn none() -> PermNeeds {
    PermNeeds::default()
}

fn exact_writes(scopes: &[&'static str]) -> PermNeeds {
    PermNeeds { all: writes(scopes), exact: true, ..Default::default() }
}

/// `actionPermissionTable`, sorted by the canonical name (lower case, "owner/repo[/path]") of the action. See
/// action_permissions.go for the words of the documentation each entry comes from.
pub static ACTION_PERMISSION_TABLE: &[ActionPermission] = &[
    // "Ensure that the following permissions are set: id-token: write, attestations: write"
    ActionPermission { name: "actions/attest", source: "https://github.com/actions/attest#usage", needs: attest_needs },
    ActionPermission {
        name: "actions/attest-build-provenance",
        source: "https://github.com/actions/attest-build-provenance#usage",
        needs: attest_needs,
    },
    // The token needs "contents: read" to clone a private repository: pedantic, and not judged when the step clones
    // another repository, uses an SSH key or has a token of its own
    ActionPermission {
        name: "actions/checkout",
        source: "https://github.com/actions/checkout#recommended-permissions",
        needs: |s| {
            if !s.token_is_github_token("token") || s.set("ssh-key") || s.set("repository") {
                return none();
            }
            PermNeeds {
                all: vec![PermNeed { scope: "contents", level: LEVEL_READ }],
                pedantic: true,
                ..Default::default()
            }
        },
    },
    // `comment-summary-in-pr` needs "pull-requests: write" (the action reads `true` as `always`)
    ActionPermission {
        name: "actions/dependency-review-action",
        source: "https://github.com/actions/dependency-review-action#configuration-options",
        needs: |s| {
            let Some(v) = s.literal("comment-summary-in-pr") else { return none() };
            if !s.token_is_github_token("repo-token")
                || (!go_equal_fold(v, "always") && !go_equal_fold(v, "on-failure") && !is_true_literal(v))
            {
                return none();
            }
            PermNeeds { all: writes(&["pull-requests"]), ..Default::default() }
        },
    },
    // "pages: write, id-token: write"; the id-token does not depend on the `token` input
    ActionPermission {
        name: "actions/deploy-pages",
        source: "https://github.com/actions/deploy-pages#usage",
        needs: |s| {
            if !s.token_is_github_token("token") {
                return PermNeeds { all: writes(&["id-token"]), ..Default::default() };
            }
            exact_writes(&["pages", "id-token"])
        },
    },
    ActionPermission {
        name: "actions/labeler",
        source: "https://github.com/actions/labeler#recommended-permissions",
        needs: |s| any_token_needs(s, "repo-token", &["pull-requests", "issues"]),
    },
    // "issues: write" or "pull-requests: write", unless it only logs (`debug-only`)
    ActionPermission {
        name: "actions/stale",
        source: "https://github.com/actions/stale#recommended-permissions",
        needs: |s| {
            if !s.token_is_github_token("repo-token") || s.flag_may_be_on("debug-only") {
                return none();
            }
            PermNeeds { any: writes(&["issues", "pull-requests"]), ..Default::default() }
        },
    },
    // OIDC with a role and no access key, web identity token file or role chaining
    ActionPermission {
        name: "aws-actions/configure-aws-credentials",
        source: "https://github.com/aws-actions/configure-aws-credentials#oidc",
        needs: |s| {
            if !s.set("role-to-assume")
                || s.set("aws-access-key-id")
                || s.set("web-identity-token-file")
                || s.any_flag_may_be_on(&["force-skip-oidc", "role-chaining"])
                || s.job_mentions(&[
                    "aws_access_key_id",
                    "aws-access-key-id",
                    "web-identity-token",
                    "aws_web_identity_token_file",
                ])
            {
                return none();
            }
            exact_writes(&["id-token"])
        },
    },
    // "id-token: write" for the OIDC login with a client-id (no `creds`, no managed identity)
    ActionPermission {
        name: "azure/login",
        source: "https://github.com/Azure/login#login-with-openid-connect-oidc-recommended",
        needs: |s| {
            if !s.set("client-id") || s.set("creds") {
                return none();
            }
            // SERVICE_PRINCIPAL (the default) with a client-id is the OIDC login; IDENTITY is a managed identity
            if s.set("auth-type") && !s.literal("auth-type").is_some_and(|v| go_equal_fold(v, "SERVICE_PRINCIPAL")) {
                return none();
            }
            exact_writes(&["id-token"])
        },
    },
    // "permissions: contents: read, actions: read, checks: write"
    ActionPermission {
        name: "dorny/test-reporter",
        source: "https://github.com/dorny/test-reporter#recommended-setup",
        needs: |s| github_token_needs(s, "token", false, &["checks"]),
    },
    // "checks: write"; `check_run: false` creates no check run
    ActionPermission {
        name: "enricomi/publish-unit-test-result-action",
        source: "https://github.com/EnricoMi/publish-unit-test-result-action#permissions",
        needs: |s| {
            if !s.token_is_github_token("github_token") {
                return none();
            }
            // Only a literal false creates no check run; true, or a value which cannot be told, still may
            if s.set("check_run") && s.literal("check_run").is_none_or(is_false_literal) {
                return none();
            }
            PermNeeds { all: writes(&["checks"]), ..Default::default() }
        },
    },
    // "security-events: write", unless `upload` is `never`
    ActionPermission {
        name: "github/codeql-action/analyze",
        source: "https://github.com/github/codeql-action#workflow-permissions",
        needs: |s| {
            if !s.token_is_github_token("token") {
                return none();
            }
            if s.set("upload") && s.literal("upload").is_none_or(|v| v == "never") {
                return none();
            }
            PermNeeds { all: writes(&["security-events"]), ..Default::default() }
        },
    },
    ActionPermission {
        name: "github/codeql-action/upload-sarif",
        source: "https://github.com/github/codeql-action/blob/main/upload-sarif/action.yml",
        needs: |s| github_token_needs(s, "token", false, &["security-events"]),
    },
    // "id-token: write" for the workload identity federation; a `credentials_json` is a key
    ActionPermission {
        name: "google-github-actions/auth",
        source: "https://github.com/google-github-actions/auth#usage",
        needs: |s| {
            if !s.set("workload_identity_provider") || s.set("credentials_json") {
                return none();
            }
            exact_writes(&["id-token"])
        },
    },
    // "contents: write, pull-requests: write" for every mode that opens a release pull request
    ActionPermission {
        name: "googleapis/release-please-action",
        source: "https://github.com/googleapis/release-please-action#basic-configuration",
        needs: |s| {
            if !s.token_is_github_token("token")
                || s.any_flag_may_be_on(&["skip-github-release", "skip-github-pull-request", "fork"])
            {
                return none();
            }
            PermNeeds { all: writes(&["contents", "pull-requests"]), ..Default::default() }
        },
    },
    // "contents: write", not judged with an SSH key or another repository
    ActionPermission {
        name: "jamesives/github-pages-deploy-action",
        source: "https://github.com/JamesIves/github-pages-deploy-action#getting-started-airplane",
        needs: |s| {
            if !s.token_is_github_token("token") || s.set("ssh-key") || s.set("repository-name") {
                return none();
            }
            exact_writes(&["contents"])
        },
    },
    ActionPermission {
        name: "marocchino/sticky-pull-request-comment",
        source: "https://github.com/marocchino/sticky-pull-request-comment#usage",
        needs: |s| any_token_needs(s, "github_token", &["pull-requests", "issues"]),
    },
    ActionPermission {
        name: "ncipollo/release-action",
        source: "https://github.com/ncipollo/release-action#example-workflow",
        needs: |s| github_token_needs(s, "token", true, &["contents"]),
    },
    // "permissions: id-token: write", the action exchanges the OIDC token for an API key
    ActionPermission {
        name: "nuget/login",
        source: "https://github.com/NuGet/login#usage",
        needs: |_| exact_writes(&["id-token"]),
    },
    // With `github_token` the job needs "contents: write"; a deploy key, a personal token or an external repository
    // are other credentials
    ActionPermission {
        name: "peaceiris/actions-gh-pages",
        source: "https://github.com/peaceiris/actions-gh-pages#%EF%B8%8F-first-deployment-with-github_token",
        needs: |s| {
            if !s.set("github_token")
                || !s.token_is_github_token("github_token")
                || s.set("deploy_key")
                || s.set("personal_token")
                || s.set("external_repository")
            {
                return none();
            }
            exact_writes(&["contents"])
        },
    },
    // `token` opens the pull request; `branch-token` pushes the branch; `push-to-fork` needs a token of its own
    ActionPermission {
        name: "peter-evans/create-pull-request",
        source: "https://github.com/peter-evans/create-pull-request#token",
        needs: |s| {
            if !s.token_is_github_token("token") || s.set("push-to-fork") {
                return none();
            }
            if !s.token_is_github_token("branch-token") {
                return PermNeeds { all: writes(&["pull-requests"]), ..Default::default() };
            }
            exact_writes(&["contents", "pull-requests"])
        },
    },
    // "id-token: write" for trusted publishing, without a username or password
    ActionPermission {
        name: "pypa/gh-action-pypi-publish",
        source: "https://github.com/pypa/gh-action-pypi-publish#trusted-publishing",
        needs: |s| {
            if s.set("password") || s.set("user") {
                return none();
            }
            exact_writes(&["id-token"])
        },
    },
    // release-drafter/release-drafter has no entry on purpose: whether a run writes depends on its dry-run mode
    ActionPermission {
        name: "release-drafter/release-drafter/autolabeler",
        source: "https://github.com/release-drafter/release-drafter#autolabeler",
        needs: |s| github_token_needs(s, "token", false, &["pull-requests"]),
    },
    // "id-token: write" for the trusted publisher (a `role-to-assume`); an `api-token` is a secret
    ActionPermission {
        name: "rubygems/configure-rubygems-credentials",
        source: "https://github.com/rubygems/configure-rubygems-credentials#trusted-publisher-recommended",
        needs: |s| {
            if !s.set("role-to-assume") || s.set("api-token") {
                return none();
            }
            exact_writes(&["id-token"])
        },
    },
    // "contents: write", and "discussions: write" with `discussion_category_name`; the token is the input `token` or
    // the environment variable GITHUB_TOKEN of older versions
    ActionPermission {
        name: "softprops/action-gh-release",
        source: "https://github.com/softprops/action-gh-release#permissions",
        needs: |s| {
            if !s.token_is_github_token("token") || !s.env_token_is_github_token("GITHUB_TOKEN") {
                return none();
            }
            if s.set("discussion_category_name") {
                return exact_writes(&["contents", "discussions"]);
            }
            exact_writes(&["contents"])
        },
    },
];

/// The entry of the action with the canonical name.
pub fn action_permission(name: &str) -> Option<&'static ActionPermission> {
    ACTION_PERMISSION_TABLE.binary_search_by_key(&name, |e| e.name).ok().map(|i| &ACTION_PERMISSION_TABLE[i])
}
