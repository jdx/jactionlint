//! The port of rule_cache_poisoning.go and rule_cache_poisoning_credentials.go: caches restored in release jobs and
//! written by privileged triggers. The scenarios of the runs that publish (cache_gate.go) are in [`gate`].

mod credentials;
pub(crate) mod gate;

use std::collections::{BTreeMap, HashMap, HashSet};
use std::sync::LazyLock;

use jactionlint_core::gofmt::{go_equal_fold, go_quote, go_to_lower};
use jactionlint_expr::eval::{Value, from_json};
use jactionlint_expr::{ExprNode, visit_expr_node};
use jactionlint_workflow::ast::{
    Env, Event, Exec, ExecAction, Job, Permissions, Step, Str, WebhookEventFilter, Workflow, go_space,
};
use jactionlint_workflow::uses::{RefKind, UsesKind, UsesRef};
use regex::Regex;

use crate::pass::{Pass, VisitResult};
use crate::rule::{ActionScope, Rule, RuleBase, RuleFactory};
use crate::rules::triggers_util::{rule_enabled, tag_filter_matches};
use crate::support::gate::{
    GateValue, REF_PREFIX_KEY, Tri, TriggerScenario, eval_gate, parse_gate_expression, scenario,
};
use crate::support::helpers::SECRET_REF_RE;
use crate::support::popular::comment_version;
use crate::support::posture::{
    PRIVILEGED_TRIGGERS, action_input, flatten_steps, is_false_literal, is_true_literal, step_action,
};
use gate::{
    cache_can_run_on_release_trigger, gate_allows_run, gate_input_is_redundant, scenario_branch_push, scenario_release,
    tag_push_scenarios,
};

const ID: &str = "cache-poisoning";

fn trim(s: &str) -> &str {
    s.trim_matches(go_space)
}

/// `looksAtTrigger`: the text mentions the event or the ref which started the run: github.event_name, github.ref,
/// github.ref_name or github.ref_type. A tag ref in a text does not count: it may be compared with a value which is
/// not the ref of the run (github.event.ref in a release).
pub(crate) fn looks_at_trigger(v: &str) -> bool {
    v.contains("github.event_name") || v.contains("github.ref")
}

/// `majorVersionRegex`: the major version of a tag such as v3.1.0.
static MAJOR_VERSION_RE: LazyLock<Regex> = LazyLock::new(|| Regex::new(r"^v?([0-9]+)").unwrap());

/// `majorOf`: the major version of a ref that is a version tag.
pub(crate) fn major_of(u: &UsesRef) -> Option<i64> {
    if u.ref_kind != RefKind::SemverTag {
        return None;
    }
    MAJOR_VERSION_RE.captures(&u.reference)?[1].parse().ok()
}

/// `withCommentVersion`: the reference of a step, as the version of its comment when the action is pinned to a
/// commit and the comment says which version that is ("# v10.0.0"). Rules that decide by the version of an action
/// can then tell it from a commit hash. The reference is returned as it is when there is no such comment.
pub(crate) fn with_comment_version(w: &Workflow, a: &ExecAction, u: &UsesRef) -> UsesRef {
    if u.ref_kind != RefKind::FullSha {
        return u.clone();
    }
    let Some(uses) = a.uses.as_ref().filter(|s| s.pos.line > 0) else { return u.clone() };
    let Some(v) = w.comments.inline(uses.pos.line).and_then(|c| comment_version(&c.text)) else { return u.clone() };
    let mut cp = u.clone();
    cp.reference = v;
    cp.ref_kind = RefKind::SemverTag;
    cp
}

/// `inputEnabled`: the input is set to something which is neither empty nor a literal false.
fn input_enabled(a: &ExecAction, name: &str) -> bool {
    action_input(a, name).is_some_and(|v| !v.is_empty() && !is_false_literal(v))
}

type Reads = fn(&ExecAction, &UsesRef) -> (bool, String);

fn yes(h: &str) -> (bool, String) {
    (true, h.to_string())
}

fn no() -> (bool, String) {
    (false, String::new())
}

fn when(b: bool, h: &str) -> (bool, String) {
    (b, h.to_string())
}

fn lookup_only(a: &ExecAction, _: &UsesRef) -> (bool, String) {
    if action_input(a, "lookup-only").is_some_and(is_true_literal) {
        return no();
    }
    yes("remove this step or set \"lookup-only: true\"")
}

fn cache_input(a: &ExecAction, _: &UsesRef) -> (bool, String) {
    when(input_enabled(a, "cache"), "remove the \"cache\" input")
}

fn cache_disabled(a: &ExecAction, _: &UsesRef) -> (bool, String) {
    if action_input(a, "cache-disabled").is_some_and(is_true_literal) {
        return no();
    }
    yes("set \"cache-disabled: true\"")
}

fn cache_not_false(a: &ExecAction, _: &UsesRef) -> (bool, String) {
    if action_input(a, "cache").is_some_and(is_false_literal) {
        return no();
    }
    yes("set \"cache: false\"")
}

fn remove_step(_: &ExecAction, _: &UsesRef) -> (bool, String) {
    yes("remove this step")
}

/// `cacheActions`: the actions that restore a cache, with whether a use of the action restores one and a short
/// hint how to switch that off. It is not exhaustive: it has the actions of GitHub and the popular third-party ones
/// whose caching behavior is known.
static CACHE_ACTIONS: &[(&str, Reads)] = &[
    ("actions/cache", lookup_only),
    ("actions/cache/restore", lookup_only),
    // "package-manager-cache: false" only turns off the automatic caching of v5. An explicit "cache" input still
    // restores a cache.
    ("actions/setup-node", cache_input),
    ("actions/setup-python", cache_input),
    ("actions/setup-java", cache_input),
    ("actions/setup-dotnet", |a, _| {
        let v = action_input(a, "cache");
        when(v.is_some_and(|v| !is_false_literal(v) && !v.is_empty()), "remove the \"cache\" input")
    }),
    ("actions/setup-go", |a, u| {
        let v = action_input(a, "cache");
        if v.is_some_and(is_false_literal) {
            return no();
        }
        if v.is_none()
            && u.ref_kind == RefKind::SemverTag
            && let Some(m) = MAJOR_VERSION_RE.captures(&u.reference)
            && let Ok(major) = m[1].parse::<i64>()
            && major < 4
        {
            return no(); // Caching is on by default since v4
        }
        yes("set \"cache: false\"")
    }),
    ("ruby/setup-ruby", |a, _| when(input_enabled(a, "bundler-cache"), "remove the \"bundler-cache\" input")),
    ("astral-sh/setup-uv", |a, u| {
        // "auto" is the default and enables the cache on GitHub-hosted runners. From v10 it does not on the events
        // that are open to cache poisoning (zizmor#2320)
        let v = action_input(a, "enable-cache");
        if v.is_some_and(is_false_literal) {
            return no();
        }
        if v.is_none_or(|v| go_equal_fold(trim(v), "auto")) && major_of(u).is_some_and(|m| m >= 10) {
            return no();
        }
        yes("set \"enable-cache: false\"")
    }),
    ("swatinem/rust-cache", lookup_only),
    ("jdx/mise-action", cache_not_false),
    // "cache: true" restores node_modules with actions/cache (it also needs "run-install: true"; the action fails
    // without)
    ("jdx/aube-action", cache_input),
    ("gradle/actions/setup-gradle", cache_disabled),
    ("gradle/gradle-build-action", cache_disabled),
    ("docker/build-push-action", |a, _| {
        when(action_input(a, "cache-from").unwrap_or_default().contains("type=gha"), "remove the \"cache-from\" input")
    }),
    ("docker/setup-buildx-action", |a, u| {
        // The buildx binary is cached in the GitHub Actions cache unless "cache-binary" is false (input of v3), but
        // the action downloads it only when "version" is set or the runner has no buildx. The images of the runners
        // of GitHub have it, so without "version" nothing is restored there (zizmor asks for "version" too).
        if action_input(a, "cache-binary").is_some_and(is_false_literal) {
            return no();
        }
        if trim(action_input(a, "version").unwrap_or_default()).is_empty() {
            return no();
        }
        if major_of(u).is_some_and(|m| m < 3) {
            return no();
        }
        yes("set \"cache-binary: false\"")
    }),
    ("oven-sh/setup-bun", |a, _| {
        // the downloaded bun executable is cached unless "no-cache" is true
        if action_input(a, "no-cache").is_some_and(is_true_literal) {
            return no();
        }
        yes("set \"no-cache: true\"")
    }),
    // it runs Swatinem/rust-cache unless "cache" is false
    ("actions-rust-lang/setup-rust-toolchain", cache_not_false),
    // "cache: true" caches the pnpm store (the input is "false" by default)
    ("pnpm/action-setup", cache_input),
    // "cache: true" restores the pnpm store, keyed on the lock file. "save-cache: false" only stops the saving.
    ("pnpm/setup", cache_input),
    // "cache" names the build tool ("maven", "gradle" or "sbt") whose dependencies are cached
    ("graalvm/setup-graalvm", cache_input),
    ("ramsey/composer-install", |a, _| {
        // the Composer cache is restored unless "ignore-cache" says so (see ramsey/composer-install
        // bin/should_cache.sh)
        if action_input(a, "ignore-cache").is_some_and(composer_ignores_cache) {
            return no();
        }
        yes("set \"ignore-cache: true\"")
    }),
    ("mlugg/setup-zig", |a, _| {
        if action_input(a, "use-cache").is_some_and(is_false_literal) {
            return no();
        }
        yes("set \"use-cache: false\"")
    }),
    ("pyo3/maturin-action", |a, _| {
        // "sccache: true" (or "cache: sccache") makes the action set SCCACHE_GHA_ENABLED, which makes sccache
        // restore its compiler outputs from the GitHub Actions cache
        if input_enabled(a, "sccache") {
            return yes("remove the \"sccache\" input");
        }
        if action_input(a, "cache").is_some_and(|v| go_equal_fold(trim(v), "sccache")) {
            return yes("remove the \"cache\" input");
        }
        no()
    }),
    // the action only installs sccache; cacheEnvSwitch says what makes sccache use the GitHub Actions cache
    ("mozilla-actions/sccache-action", |_, _| yes("do not set SCCACHE_GHA_ENABLED")),
    ("awalsh128/cache-apt-pkgs-action", remove_step),
    ("nix-community/cache-nix-action", remove_step),
    ("hendrikmuhs/ccache-action", remove_step),
    ("determinatesystems/magic-nix-cache-action", remove_step),
];

/// `composerIgnoresCache`: the value of the "ignore-cache" input of ramsey/composer-install turns its cache off. The
/// action compares the text with 1, yes, Yes, y, Y, true and True; any other value (an expression included, which is
/// not known) leaves the cache on.
fn composer_ignores_cache(v: &str) -> bool {
    matches!(trim(v), "1" | "yes" | "Yes" | "y" | "Y" | "true" | "True")
}

/// `buildxMayDownload`: the pedantic reading of docker/setup-buildx-action: without "version" the action downloads
/// buildx, and restores it from the cache, only on a runner that has none. The runners of GitHub have it, a
/// self-hosted runner may not, and the rule does not know which one the job runs on.
fn buildx_may_download(a: &ExecAction, u: &UsesRef) -> (bool, String) {
    if action_input(a, "cache-binary").is_some_and(is_false_literal) {
        return no();
    }
    if major_of(u).is_some_and(|m| m < 3) {
        return no();
    }
    yes("set \"cache-binary: false\"")
}

/// `cacheEnvSwitch`: the actions which restore a cache only when an environment variable says so (of the step, the
/// job or the workflow, or written to GITHUB_ENV by a script of the job).
fn cache_env_switch(name: &str) -> Option<&'static str> {
    (name == "mozilla-actions/sccache-action").then_some("SCCACHE_GHA_ENABLED")
}

/// `envVarState`: whether the environment sets the variable, and if so whether the value is not a false one.
fn env_var_state(e: Option<&Env>, name: &str) -> (bool, bool) {
    let Some(e) = e else { return (false, false) };
    for v in e.vars.iter().flat_map(|m| m.values()) {
        if !go_equal_fold(&v.name.value, name) {
            continue;
        }
        let val = trim(&v.value.value);
        return (true, !val.is_empty() && !is_false_literal(val) && val != "0");
    }
    (false, false)
}

/// `setupNodeCachesAutomatically`: whether actions/setup-node restores the cache of the package manager on its own.
/// From v5 it does when package.json names a package manager and "package-manager-cache" is not false (see
/// [`package_manager_of`]). Without a repository to look at (root is "") the answer is yes.
fn setup_node_caches_automatically(a: &ExecAction, u: &UsesRef, root: &str) -> (bool, String) {
    const HINT: &str = "set \"package-manager-cache: false\"";
    if action_input(a, "package-manager-cache").is_some_and(is_false_literal) {
        return no();
    }
    let major = major_of(u);
    if major.is_some_and(|m| m < 5) {
        return no();
    }
    if root.is_empty() {
        return yes(&format!("{HINT}. the action caches on its own when package.json has a \"packageManager\" field"));
    }
    let file = std::path::Path::new(root).join("package.json");
    let pm = package_manager_of(&file, major.is_none_or(|m| m >= 6));
    if pm.is_empty() {
        return no();
    }
    (true, format!("{HINT}. package.json has \"packageManager\": \"{pm}\", so the action caches on its own"))
}

/// `npmPackageManagerRe`: the pattern with which setup-node v6 recognizes npm: "npm", "npm@10" or "^npm@10".
static NPM_PACKAGE_MANAGER_RE: LazyLock<Regex> = LazyLock::new(|| Regex::new(r"^(\^)?npm(@.*)?$").unwrap());

/// The field of a JSON object which `encoding/json` decodes into a struct field of the name: the exact name, or else
/// one which equals it ignoring case.
fn json_field<'v>(m: &'v BTreeMap<String, Value>, name: &str) -> Option<&'v Value> {
    m.get(name).or_else(|| m.iter().find(|(k, _)| go_equal_fold(k, name)).map(|(_, v)| v))
}

/// `packageManagerOf`: the name of the package manager that package.json selects for the automatic caching of
/// setup-node, or "" when the file does not exist or does not select one. v5 reads only the top-level
/// "packageManager" ("npm@10", "^pnpm@9" for npm, yarn and pnpm), v6 and later check every entry of
/// "devEngines.packageManager" and then the top-level field, and know npm only.
fn package_manager_of(file: &std::path::Path, v6: bool) -> String {
    let Ok(b) = std::fs::read(file) else { return String::new() };
    let Ok(doc) = from_json(&String::from_utf8_lossy(&b)) else { return String::new() };
    // json.Unmarshal into the struct of v2: an object or null, and "devEngines" an object or null
    let (top, dev_pm) = match &doc {
        Value::Null => (None, None),
        Value::Object(m) => {
            let dev = match json_field(m, "devEngines") {
                None | Some(Value::Null) => None,
                Some(Value::Object(d)) => json_field(d, "packageManager"),
                Some(_) => return String::new(),
            };
            (json_field(m, "packageManager"), dev)
        }
        _ => return String::new(),
    };
    let top = match top {
        Some(Value::String(s)) => s.as_str(),
        _ => "",
    };
    if !v6 {
        if let Some((name, _)) = top.strip_prefix('^').unwrap_or(top).split_once('@')
            && matches!(name, "npm" | "yarn" | "pnpm")
        {
            return name.to_string();
        }
        return String::new();
    }
    let is_npm = |v: Option<&Value>| matches!(v, Some(Value::String(s)) if NPM_PACKAGE_MANAGER_RE.is_match(s));
    match dev_pm {
        // a list of objects (null entries are empty objects), or one object
        Some(Value::Array(many)) if many.iter().all(|m| matches!(m, Value::Object(_) | Value::Null)) => {
            for m in many.iter() {
                if let Value::Object(o) = m
                    && is_npm(json_field(o, "name"))
                {
                    return "npm".to_string();
                }
            }
        }
        Some(Value::Object(o)) if is_npm(json_field(o, "name")) => return "npm".to_string(),
        _ => {}
    }
    if NPM_PACKAGE_MANAGER_RE.is_match(top) {
        return "npm".to_string();
    }
    String::new()
}

/// `publishingActions`: actions that publish a release or a package. A job using one of them is a release job
/// whatever triggers the workflow.
static PUBLISHING_ACTIONS: &[&str] = &[
    "pypa/gh-action-pypi-publish",
    "softprops/action-gh-release",
    "ncipollo/release-action",
    "goreleaser/goreleaser-action",
    "rubygems/release-gem",
    "svenstaro/upload-release-action",
    "js-devtools/npm-publish",
    "actions/create-release",
    "actions/upload-release-asset",
    "actions/deploy-pages",
    "peaceiris/actions-gh-pages",
    "jamesives/github-pages-deploy-action",
    "cloudflare/wrangler-action",
    "googleapis/release-please-action",
    "google-github-actions/release-please-action",
    "cycjimmy/semantic-release-action",
    "marvinpinto/action-automatic-releases",
    "helm/chart-releaser-action",
    "getsentry/action-release",
    "jasonetco/build-and-tag-action",
    "actions/publish-action",
    "vedantmgoyal9/winget-releaser",
    "tauri-apps/tauri-action",
    "changesets/action",
    "crazy-max/ghaction-github-release",
    "haaleo/publish-vscode-extension",
    "elgohr/publish-docker-github-action",
    "rust-lang/crates-io-auth-action",
    "redhat-actions/push-to-registry",
    "taiki-e/upload-rust-binary-action",
    "taiki-e/create-gh-release-action",
    "shogo82148/actions-upload-release-asset",
    "mislav/bump-homebrew-formula-action",
    "dawidd6/action-homebrew-bump-formula",
    "azure/webapps-deploy",
    "azure/functions-action",
    "azure/static-web-apps-deploy",
    "google-github-actions/deploy-cloudrun",
    "google-github-actions/deploy-appengine",
    "aws-actions/amazon-ecs-deploy-task-definition",
    "amondnet/vercel-action",
    "nwtgck/actions-netlify",
    "r0adkll/upload-google-play",
    "apple-actions/upload-testflight-build",
    "jreleaser/release-action",
    "release-drafter/release-drafter",
    "aws-actions/aws-cloudformation-github-deploy",
    "azure/aci-deploy",
    "azure/container-apps-deploy-action",
    "azure/sql-action",
    "google-github-actions/deploy-cloud-functions",
];

/// `publishCommandRegex`: a command of a `run:` script that publishes a release or a package. `\b`, `\s` and `\w`
/// are ASCII, as in Go.
static PUBLISH_COMMAND_RE: LazyLock<Regex> = LazyLock::new(|| {
    let re = r"(?m)\b(cargo\s+publish|npm\s+publish|pnpm\s+publish|aube\s+publish|yarn\s+(npm\s+)?publish|cargo\s+(mono|workspaces)\s+publish|(?:pnpm|npx)\s+(?:-r\s+)?changeset\s+publish|lerna\s+publish|semantic-release|ovsx\s+publish|dotnet\s+nuget\s+push|(?:dart|flutter)\s+pub\s+publish|helm\s+push|oras\s+push|twine\s+upload|gem\s+push|poetry\s+publish|uv\s+publish|docker\s+push|gh\s+release\s+(create|upload)|goreleaser\s+(release|publish)|vsce\s+publish|mvn\b[^\n]*\bdeploy|gradle\w*\s+[^\n]*\bpublish)\b";
    Regex::new(&re.replace(r"\b", r"(?-u:\b)").replace(r"\s", r"[\t\n\f\r ]").replace(r"\w", r"[0-9A-Za-z_]")).unwrap()
});

/// `releaseTrigger`: how the events publish a release ("runs on the release event" or "runs on pushed tags"), or ""
/// when they do not, and the runs of the events that publish.
fn release_trigger<'e>(events: impl IntoIterator<Item = &'e Event>, loose: bool) -> (String, Vec<TriggerScenario>) {
    let mut why = String::new();
    let mut scenarios = Vec::new();
    for e in events {
        let Event::Webhook(ev) = e else { continue };
        let name = e.event_name();
        if name == "release" {
            why = "runs on the release event".to_string();
            scenarios.push(scenario_release());
        }
        if name == "push" && tag_filter_matches(ev.tags.as_ref()) {
            if why.is_empty() {
                why = "runs on pushed tags".to_string();
            }
            scenarios.extend(tag_push_scenarios(ev.tags.as_ref()));
        }
        if name == "push"
            && (release_branch_filter(ev.branches.as_ref()) || loose && names_release_branch(ev.branches.as_ref()))
        {
            if why.is_empty() {
                why = "runs on pushes to release branches".to_string();
            }
            scenarios.push(scenario_branch_push());
        }
    }
    (why, scenarios)
}

/// `releaseBranchRe`: the name of a branch that is made to release: "release", "releases/**", "release/v1.x",
/// "release-*". A name that only starts with the word ("releaser", "release_notes") does not count.
static RELEASE_BRANCH_RE: LazyLock<Regex> = LazyLock::new(|| Regex::new(r"^releases?(?:[/-].*)?$").unwrap());

/// `releaseBranchFilter`: a `branches` filter names release branches and nothing else: every positive pattern is
/// one. A filter that also lists main or a wildcard is the filter of the ordinary checks.
fn release_branch_filter(f: Option<&WebhookEventFilter>) -> bool {
    let Some(f) = f.filter(|f| !f.is_empty()) else { return false };
    let mut positive = 0;
    for v in &f.values {
        let pat = go_to_lower(trim(&v.value));
        if pat.starts_with('!') {
            continue;
        }
        if !RELEASE_BRANCH_RE.is_match(&pat) {
            return false;
        }
        positive += 1;
    }
    positive > 0
}

/// `namesReleaseBranch`: a `branches` filter has a positive pattern that names a release branch, whatever else it
/// lists. zizmor takes that for a release trigger, so the rule asks for it with the option pedantic only.
fn names_release_branch(f: Option<&WebhookEventFilter>) -> bool {
    let Some(f) = f.filter(|f| !f.is_empty()) else { return false };
    f.values.iter().any(|v| {
        let pat = go_to_lower(trim(&v.value));
        !pat.starts_with('!') && pat.contains("release")
    })
}

/// `eventScenarios`: one run per event. A push event runs for a branch push when it has a branch filter or no ref
/// filter at all, and for a tag push when it has a tag filter (which lets the tag through) or no ref filter at all.
fn event_scenarios<'e>(events: impl IntoIterator<Item = &'e Event>) -> Vec<TriggerScenario> {
    let mut ret = Vec::new();
    for e in events {
        let ev = match e {
            Event::Webhook(ev) if e.event_name() == "push" => ev,
            _ => {
                ret.push(scenario(&[("event_name", e.event_name())]));
                continue;
            }
        };
        let branch_filter = ev.branches.is_some() || ev.branches_ignore.is_some();
        let tag_filter = ev.tags.is_some() || ev.tags_ignore.is_some();
        if branch_filter || !tag_filter {
            ret.push(scenario(&[("event_name", "push"), (REF_PREFIX_KEY, "refs/heads/")]));
        }
        if !branch_filter && !tag_filter || tag_filter && (ev.tags.is_none() || tag_filter_matches(ev.tags.as_ref())) {
            ret.extend(tag_push_scenarios(ev.tags.as_ref()));
        }
    }
    ret
}

/// `RuleCachePoisoning`: two ways the GitHub Actions cache turns into an attack path:
///
/// - a job that publishes artifacts (a workflow triggered by a release or by pushed tags, or a job using a
///   publishing action or command) restores a cache. `cache-mode: none` at the workflow or the job switches caching
///   off.
/// - a workflow on a privileged trigger saves a cache with `cache-mode: write` or `write-only`, which lets untrusted
///   code plant the entries that release workflows later restore.
///
/// v2 checks the jobs in `VisitJobPre`; the port checks them in the order of the file when it visits the workflow,
/// since it needs the whole workflow for each.
pub struct RuleCachePoisoning {
    base: RuleBase,
    /// The root of the repository, "" when unknown.
    root: String,
    /// The workflow is a release workflow only because it runs on pushed tags or release branches.
    tag_only: bool,
    /// Why the workflow is a release workflow, or "".
    release_why: String,
    /// The privileged trigger of the workflow, or "".
    privileged: String,
    /// The pedantic checks run: the heuristics of zizmor for what is a release.
    loose: bool,
    /// The runs of a release workflow that publish.
    scenarios: Vec<TriggerScenario>,
    /// One run per event of the workflow, for a job that publishes in a workflow which is not triggered by a release.
    event_scenarios: Vec<TriggerScenario>,
}

impl RuleCachePoisoning {
    pub fn new(root: &str) -> RuleCachePoisoning {
        RuleCachePoisoning {
            base: RuleBase::new(
                ID,
                "Checks for caches restored in release workflows and caches written by privileged triggers",
            ),
            root: root.to_string(),
            tag_only: false,
            release_why: String::new(),
            privileged: String::new(),
            loose: false,
            scenarios: Vec::new(),
            event_scenarios: Vec::new(),
        }
    }

    fn check_write(&mut self, m: Option<&Str>) {
        let Some(m) = m else { return };
        if m.value != "write" && m.value != "write-only" {
            return;
        }
        let msg = format!(
            "\"cache-mode: {}\" lets code triggered by {} write cache entries that other workflows, including release workflows, restore later. use \"cache-mode: read\" or \"none\"",
            m.value,
            go_quote(&self.privileged)
        );
        self.base.report_id(ID, m.pos, msg);
    }

    /// `VisitJobPre`.
    fn check_job(&mut self, wf: &Workflow, n: &Job) {
        if !self.privileged.is_empty() {
            self.check_write(n.cache_mode.as_ref());
        }
        if self.loose {
            self.check_credential_caches(wf, n);
        }

        if n.cache_mode.as_ref().or(wf.cache_mode.as_ref()).is_some_and(|m| m.value == "none") {
            return;
        }

        let steps = flatten_steps(n.steps.as_deref().unwrap_or_default());
        let mut why = self.release_why.clone();
        let mut scenarios = self.scenarios.clone();
        if !why.is_empty()
            && self.tag_only
            && !self.loose
            && cannot_publish(wf, n)
            && !feeds_publishing_job(wf, n, &scenarios)
        {
            why.clear(); // a tag only starts a check here, see cannot_publish
        }
        if why.is_empty() {
            // a publishing job in a workflow which is not a release workflow
            why = publishing_reason(&steps);
            if why.is_empty() {
                return;
            }
            // the tag push of a tag-only workflow is a run too, and the only one that has a tag as its ref
            scenarios = self.event_scenarios.iter().chain(&self.scenarios).cloned().collect();
        }
        for s in steps {
            let Some((a, r)) = step_action(s) else { continue };
            if r.kind != UsesKind::Action || a.inputs_unknown() {
                // the inputs which turn the cache off may be in a "with:" that is an expression
                continue;
            }
            let name = r.canonical_name();
            let Some((_, reads)) = CACHE_ACTIONS.iter().find(|(n, _)| *n == name) else { continue };
            let (mut reads, mut hint) = reads(a, &with_comment_version(wf, a, &r));
            if !reads && name == "actions/setup-node" {
                let root = if wf.action.is_some() { "" } else { self.root.as_str() }; // the workspace of the caller decides
                (reads, hint) = setup_node_caches_automatically(a, &with_comment_version(wf, a, &r), root);
            }
            if !reads && self.loose && name == "docker/setup-buildx-action" {
                (reads, hint) = buildx_may_download(a, &with_comment_version(wf, a, &r));
            }
            if !reads
                || !cache_can_run_on_release_trigger(Some(n), s, a, &name, &scenarios)
                || self.callers_turn_cache_off(wf, a, &name)
            {
                continue;
            }
            if let Some(v) = cache_env_switch(&name)
                && !cache_env_on(wf, n, s, v)
            {
                continue;
            }
            let msg = format!(
                "{name} restores a cache although {why}, so a poisoned cache entry can end up in the published artifacts. {hint}, or set \"cache-mode: none\" on the job{}",
                caller_job(wf)
            );
            let pos = a.uses.as_ref().map(|u| u.pos).unwrap_or_default();
            self.base.report_id(ID, pos, msg);
        }
    }

    /// `callersTurnCacheOff`: the step of a composite action restores a cache only when the input of the action says
    /// so, and every release workflow that calls the action sets that input to switch the cache off. Without a call
    /// that is known to pass the value, the answer is no.
    fn callers_turn_cache_off(&self, wf: &Workflow, a: &ExecAction, name: &str) -> bool {
        if !wf.action.as_ref().and_then(|x| x.callers.as_deref()).is_some_and(|c| c.known()) {
            return false;
        }
        for g in cache_gate_inputs(name) {
            let Some(v) = action_input(a, g.input) else { continue };
            if gate_input_is_redundant(name, a, g.input, &[]) {
                continue;
            }
            let Some(m) = INPUT_REF_RE.captures(trim(v)) else { continue };
            if self.every_release_caller_sets(wf, &m[1], g) {
                return true;
            }
        }
        false
    }

    /// `everyReleaseCallerSets`: every release workflow that runs the action passes the input with a value that
    /// switches the cache off, or leaves the input out and the default of the action switches it off. An expression
    /// which cannot be evaluated keeps the finding.
    fn every_release_caller_sets(&self, wf: &Workflow, input: &str, g: &CacheGate) -> bool {
        let off = |v: &str, scenarios: &[TriggerScenario]| {
            let v = trim(v);
            if g.off_when_true && g.offs(v) || !g.off_when_true && is_false_literal(v) {
                return true;
            }
            if !v.contains("${{") || scenarios.is_empty() {
                return false;
            }
            let Some(e) = parse_gate_expression(v) else { return false };
            scenarios.iter().all(|sc| value_switches_off(&eval_gate(&e, sc), g))
        };
        let Some(action) = &wf.action else { return false };
        let mut def = None;
        for i in &action.inputs {
            if go_equal_fold(&i.id.value, input)
                && let Some(d) = &i.default
            {
                def = Some(d.value.as_str());
            }
        }
        let mut releasing = 0;
        for cl in action.callers.iter().flat_map(|c| &c.callers) {
            let (why, scenarios) = release_trigger(&cl.events, self.loose);
            if why.is_empty() {
                continue;
            }
            releasing += 1;
            if cl.calls.is_empty() {
                return false;
            }
            for call in &cl.calls {
                match action_input(call, input) {
                    Some(v) if off(v, &scenarios) => {}
                    None if def.is_some_and(|d| off(d, &[])) => {}
                    _ => return false,
                }
            }
        }
        releasing > 0
    }
}

/// `cacheEnvOn`: the variable that switches the cache of an action on is set for the step. The most specific value
/// decides: the env of the step, then the env of the job, then the env of the workflow. A script of the job that
/// mentions the variable keeps the finding unless the step sets it. In a composite action the variable may come from
/// the workflow that calls it, so the finding stays unless the step switches it off.
fn cache_env_on(wf: &Workflow, j: &Job, s: &Step, name: &str) -> bool {
    let (set, on) = env_var_state(s.env.as_ref(), name);
    if set {
        return on;
    }
    for st in flatten_steps(j.steps.as_deref().unwrap_or_default()) {
        if let Some(Exec::Run(r)) = &st.exec
            && r.run.as_ref().is_some_and(|r| r.value.contains(name))
        {
            return true;
        }
    }
    for e in [j.env.as_ref(), wf.env.as_ref()] {
        let (set, on) = env_var_state(e, name);
        if set {
            return on;
        }
    }
    wf.action.is_some() // the caller may set it, which is not known: the finding stays
}

/// The permissions of the job, or of the workflow when the job has none.
fn permissions_of<'w>(wf: &'w Workflow, j: &'w Job) -> Option<&'w Permissions> {
    j.permissions.as_ref().or(wf.permissions.as_ref())
}

/// `cannotPublish`: a job of a workflow that runs on pushed tags is a check and not a release: the workflow grants
/// nothing but read access, and the job has no environment, calls no reusable workflow and reads no secret other
/// than GITHUB_TOKEN. Without `permissions:` the token is whatever the repository sets, so the job may publish.
fn cannot_publish(wf: &Workflow, j: &Job) -> bool {
    if j.environment.is_some() || j.workflow_call.is_some() {
        return false;
    }
    if uses_own_secret(wf, j) {
        return false; // a secret other than the token of the workflow can be the credential to publish with
    }
    let Some(p) = permissions_of(wf, j) else { return false };
    if let Some(all) = &p.all {
        return !go_equal_fold(trim(&all.value), "write-all");
    }
    !p.scopes.iter().flat_map(|m| m.values()).any(|sc| go_equal_fold(trim(&sc.value.value), "write"))
}

/// `publishScopes`: the permissions with which a job can publish something.
const PUBLISH_SCOPES: [&str; 6] = ["contents", "packages", "attestations", "pages", "deployments", "id-token"];

/// `canPublish`: the job has an environment, grants a write permission of [`PUBLISH_SCOPES`] (the job's own, or the
/// workflow's when it has none), or runs a publishing action or command. A secret alone does not count here.
fn can_publish(wf: &Workflow, j: &Job) -> bool {
    if j.environment.is_some() || !publishing_reason(&flatten_steps(j.steps.as_deref().unwrap_or_default())).is_empty()
    {
        return true;
    }
    let Some(p) = permissions_of(wf, j) else { return false };
    if let Some(all) = &p.all {
        return go_equal_fold(trim(&all.value), "write-all");
    }
    p.scopes.iter().flat_map(|m| m.values()).any(|sc| {
        go_equal_fold(trim(&sc.value.value), "write")
            && PUBLISH_SCOPES.contains(&go_to_lower(trim(&sc.name.value)).as_str())
    })
}

/// `uploadsArtifact`: the job uploads an artifact in the runs that publish.
fn uploads_artifact(j: &Job, scenarios: &[TriggerScenario]) -> bool {
    flatten_steps(j.steps.as_deref().unwrap_or_default()).iter().any(|s| {
        step_action(s).is_some_and(|(_, r)| {
            r.kind == UsesKind::Action && r.canonical_name().starts_with("actions/upload-artifact")
        }) && s.if_.as_ref().is_none_or(|c| gate_allows_run(&c.value, scenarios))
    })
}

const ALL_RESULTS: [&str; 4] = ["success", "failure", "cancelled", "skipped"];

fn needs_of(j: &Job) -> Vec<String> {
    j.needs.iter().flatten().map(|n| go_to_lower(&n.value)).collect()
}

fn job_if(j: &Job) -> &str {
    j.if_.as_ref().map_or("", |s| s.value.as_str())
}

/// The possible results of the jobs (`results` of `feedsPublishingJob`), memoised.
struct Results<'w> {
    jobs: HashMap<String, &'w Job>,
    memo: HashMap<String, Vec<&'static str>>,
    scenarios: &'w [TriggerScenario],
}

impl Results<'_> {
    fn of(&mut self, id: &str) -> Vec<&'static str> {
        if let Some(r) = self.memo.get(id) {
            return r.clone();
        }
        self.memo.insert(id.to_string(), ALL_RESULTS.to_vec()); // a cycle, while it is worked out
        let Some(job) = self.jobs.get(id).copied() else { return ALL_RESULTS.to_vec() };
        let sets = self.sets_of(&needs_of(job));
        let (can_run, can_skip) = runs_with_needs(job_if(job), self.scenarios, &sets);
        if !can_run {
            self.memo.insert(id.to_string(), vec!["skipped"]);
        } else if !can_skip {
            self.memo.insert(id.to_string(), ALL_RESULTS[..3].to_vec());
        }
        self.memo[id].clone()
    }

    fn sets_of(&mut self, needs: &[String]) -> HashMap<String, Vec<&'static str>> {
        let mut sets = HashMap::new();
        for n in needs {
            let r = self.of(n);
            sets.insert(n.clone(), r);
        }
        sets
    }
}

/// `feedsPublishingJob`: the job hands artifacts to a job that can publish: it uploads an artifact and a job that can
/// publish depends on it, directly or through other jobs. Then a poisoned cache in it ends up in the release.
///
/// Every job has a set of possible results among success, failure, cancelled and skipped. The set of j is the three
/// that ran. The set of any other job comes from its `if:` evaluated over the sets of its needs (see
/// [`runs_with_needs`]).
fn feeds_publishing_job(wf: &Workflow, j: &Job, scenarios: &[TriggerScenario]) -> bool {
    if !uploads_artifact(j, scenarios) {
        return false;
    }
    let root = go_to_lower(&j.id.value);
    let mut jobs = HashMap::new();
    let mut ids = Vec::new();
    for (id, dep) in wf.jobs.iter().flatten() {
        let id = go_to_lower(id);
        if id != root {
            jobs.insert(id.clone(), dep);
            ids.push(id);
        }
    }
    ids.sort();
    let mut reach: HashSet<String> = HashSet::from([root.clone()]);
    let mut grew = true;
    while grew {
        grew = false;
        for id in &ids {
            if !reach.contains(id) && needs_of(jobs[id]).iter().any(|n| reach.contains(n)) {
                reach.insert(id.clone());
                grew = true;
            }
        }
    }
    let mut results =
        Results { jobs: jobs.clone(), memo: HashMap::from([(root, ALL_RESULTS[..3].to_vec())]), scenarios };
    for id in &ids {
        if reach.contains(id) && can_publish(wf, jobs[id]) {
            let sets = results.sets_of(&needs_of(jobs[id]));
            if runs_with_needs(job_if(jobs[id]), scenarios, &sets).0 {
                return true;
            }
        }
    }
    false
}

/// `runsWithNeeds`: evaluates the condition of a job (empty for none) over the possible results of the jobs that it
/// needs and tells whether the job can run and whether it can be skipped. Without a status function success() is
/// added to the condition. The needed jobs that the condition names (needs.<job>.result) are tried one by one; the
/// others only matter through success(), failure() and cancelled(), which they can each make true or false.
fn runs_with_needs(
    cond: &str,
    scenarios: &[TriggerScenario],
    sets: &HashMap<String, Vec<&'static str>>,
) -> (bool, bool) {
    let mut e = None;
    if !cond.is_empty() {
        e = parse_gate_expression(cond);
        if e.is_none() {
            return (true, true);
        }
    }
    let has_status = e.as_ref().is_some_and(expr_calls_status);
    let named = e.as_ref().map(named_need_results).unwrap_or_default();
    let mut tried: Vec<&String> = Vec::new();
    let mut rest: Vec<&String> = Vec::new();
    for n in sets.keys() {
        if named.contains(n) {
            tried.push(n);
        } else {
            rest.push(n);
        }
    }
    tried.sort();
    let has = |n: &String, r: &str| sets[n].contains(&r);
    let (mut can_fail, mut can_cancel, mut all_succeed, mut any_other) = (false, false, true, false);
    for n in &rest {
        can_fail = can_fail || has(n, "failure");
        can_cancel = can_cancel || has(n, "cancelled");
        all_succeed = all_succeed && has(n, "success");
        any_other = any_other || has(n, "failure") || has(n, "cancelled") || has(n, "skipped");
    }
    // one needed job can fail while another is cancelled, so both can be true when two different jobs can do each
    let mut both = false;
    for a in &rest {
        for b in &rest {
            both = both || a != b && has(a, "failure") && has(b, "cancelled");
        }
    }
    // the choices for the jobs that are not named: success() (all succeeded, or not), failure() and cancelled()
    let mut rest_choices = Vec::new();
    for f in
        [(true, false, false), (false, false, false), (false, true, false), (false, false, true), (false, true, true)]
    {
        let (success, failure, cancelled) = f;
        if success && !all_succeed
            || failure && !can_fail
            || cancelled && !can_cancel
            || failure && cancelled && !both
            || !success && !failure && !cancelled && !any_other
        {
            continue;
        }
        rest_choices.push(f);
    }
    if rest_choices.is_empty() {
        return (true, true);
    }
    const MAX_CHOICES: i64 = 1 << 14;
    let mut choices = rest_choices.len() as i64;
    for n in &tried {
        choices *= sets[*n].len() as i64;
        if choices > MAX_CHOICES {
            choices = -1;
            break;
        }
    }
    let (mut can_run, mut can_skip) = (false, false);
    for sc in scenarios {
        // a condition that is false whatever the results are is settled first, with them left unknown
        let mut cp = scenario(&[("status.success", "?"), ("status.failure", "?"), ("status.cancelled", "?")]);
        cp.extend(sc.iter().map(|(k, v)| (k.clone(), v.clone())));
        if let Some(e) = &e
            && eval_gate(e, &cp).truth() == Tri::False
        {
            can_skip = true;
            continue;
        }
        if choices < 0 {
            return (true, true);
        }
        let combos = choices / rest_choices.len() as i64;
        for c in 0..combos {
            for &(rs, rf, rc) in &rest_choices {
                let mut cp = sc.clone();
                let (mut success, mut failed, mut cancelled) = (rs, rf, rc);
                let mut left = c as usize;
                for n in &tried {
                    let set = &sets[*n];
                    let res = set[left % set.len()];
                    left /= set.len();
                    cp.insert(format!("needs.{n}.result"), res.to_string());
                    success = success && res == "success";
                    failed = failed || res == "failure";
                    cancelled = cancelled || res == "cancelled";
                }
                cp.insert("status.success".into(), success.to_string());
                cp.insert("status.failure".into(), failed.to_string());
                cp.insert("status.cancelled".into(), cancelled.to_string());
                let mut v = e.as_ref().map_or(Tri::True, |e| eval_gate(e, &cp).truth());
                if !has_status && !success {
                    v = Tri::False;
                }
                can_run = can_run || v != Tri::False;
                can_skip = can_skip || v != Tri::True;
                if can_run && can_skip {
                    return (true, true);
                }
            }
        }
    }
    (can_run, can_skip)
}

/// `namedNeedResults`: the jobs whose result the expression reads (needs.<job>.result), in lower case.
fn named_need_results(e: &ExprNode) -> Vec<String> {
    let mut ret = Vec::new();
    visit_expr_node(e, |n, _, entering| {
        if let ExprNode::ObjectDeref { receiver, property } = n
            && entering
            && property == "result"
            && let ExprNode::ObjectDeref { receiver: r, property: job } = receiver.as_ref()
            && matches!(r.as_ref(), ExprNode::Variable { name, .. } if name == "needs")
        {
            let name = go_to_lower(job);
            if !ret.contains(&name) {
                ret.push(name);
            }
        }
    });
    ret
}

/// `exprCallsStatus`: the expression calls success(), failure(), cancelled() or always(), which stops GitHub from
/// adding success() to the condition of a job.
fn expr_calls_status(e: &ExprNode) -> bool {
    let mut found = false;
    visit_expr_node(e, |n, _, entering| {
        if let ExprNode::FuncCall { callee, .. } = n
            && entering
            && matches!(go_to_lower(callee).as_str(), "success" | "failure" | "cancelled" | "always")
        {
            found = true;
        }
    });
    found
}

/// `usesOwnSecret`: the job, or the env: of the workflow, reads a secret other than GITHUB_TOKEN.
fn uses_own_secret(wf: &Workflow, j: &Job) -> bool {
    let has = |s: Option<&Str>| {
        let Some(s) = s.filter(|s| s.value.contains("secrets")) else { return false };
        SECRET_REF_RE.captures_iter(&s.value).any(|m| {
            let name = format!("{}{}", m.get(1).map_or("", |g| g.as_str()), m.get(2).map_or("", |g| g.as_str()));
            !go_equal_fold(&name, "github_token")
        })
    };
    let env = |e: Option<&Env>| {
        let Some(e) = e else { return false };
        has(e.expression.as_ref()) || e.vars.iter().flat_map(|m| m.values()).any(|v| has(Some(&v.value)))
    };
    if env(wf.env.as_ref()) || env(j.env.as_ref()) {
        return true;
    }
    for s in j.steps.iter().flatten() {
        if env(s.env.as_ref()) {
            return true;
        }
        match &s.exec {
            Some(Exec::Run(e)) if has(e.run.as_ref()) => return true,
            Some(Exec::Action(e)) if e.inputs.iter().flat_map(|m| m.values()).any(|i| has(Some(&i.value))) => {
                return true;
            }
            _ => {}
        }
    }
    false
}

static INPUT_REF_RE: LazyLock<Regex> =
    LazyLock::new(|| Regex::new(r"^\$\{\{[\t\n\f\r ]*inputs\.([A-Za-z_][A-Za-z0-9_-]*)[\t\n\f\r ]*\}\}$").unwrap());

/// `valueSwitchesOff`: the evaluated value of an input switches the cache off: a boolean, or the string a boolean
/// becomes ("false", or "true" for an input that switches it off when true). An empty string switches off the inputs
/// that are on when set. A value that is not known never does.
pub(crate) fn value_switches_off(v: &GateValue, g: &CacheGate) -> bool {
    match v {
        GateValue::Bool(b) => {
            if g.off_when_true {
                return g.offs(if *b { "true" } else { "false" }); // a boolean becomes the text "true" or "false"
            }
            !b
        }
        GateValue::String(s) => {
            if g.off_when_true {
                return g.offs(s);
            }
            s.is_empty() || is_false_literal(s)
        }
        GateValue::Unknown => false,
    }
}

/// `cacheGate`: an input which decides whether an action uses the cache. `off_when_true` is set for the inputs that
/// switch the cache off ("lookup-only: true"); for the others a value that is empty or false switches it off.
pub(crate) struct CacheGate {
    pub input: &'static str,
    pub off_when_true: bool,
    /// Which text switches the cache off, for an input of `off_when_true` which the action reads in its own way.
    /// `None` means a literal true, in any case.
    pub off_value: Option<fn(&str) -> bool>,
}

impl CacheGate {
    const fn on(input: &'static str) -> CacheGate {
        CacheGate { input, off_when_true: false, off_value: None }
    }

    const fn off(input: &'static str) -> CacheGate {
        CacheGate { input, off_when_true: true, off_value: None }
    }

    /// `offs`: the value switches the cache off, for an input of `off_when_true`.
    pub(crate) fn offs(&self, v: &str) -> bool {
        let v = trim(v);
        match self.off_value {
            Some(f) => f(v),
            None => is_true_literal(v),
        }
    }
}

/// `cacheGateInputs`: for the actions of [`CACHE_ACTIONS`], the inputs which decide whether the action restores the
/// cache at all. Only an expression in one of these can make the caching conditional on the trigger.
pub(crate) fn cache_gate_inputs(name: &str) -> &'static [CacheGate] {
    static CACHE: [CacheGate; 1] = [CacheGate::on("cache")];
    static CACHE_BINARY: [CacheGate; 1] = [CacheGate::on("cache-binary")];
    static BUNDLER_CACHE: [CacheGate; 1] = [CacheGate::on("bundler-cache")];
    static ENABLE_CACHE: [CacheGate; 1] = [CacheGate::on("enable-cache")];
    static LOOKUP_ONLY: [CacheGate; 1] = [CacheGate::off("lookup-only")];
    static CACHE_DISABLED: [CacheGate; 1] = [CacheGate::off("cache-disabled")];
    static CACHE_FROM: [CacheGate; 1] = [CacheGate::on("cache-from")];
    static SCCACHE: [CacheGate; 1] = [CacheGate::on("sccache")];
    static NO_CACHE: [CacheGate; 1] = [CacheGate::off("no-cache")];
    static USE_CACHE: [CacheGate; 1] = [CacheGate::on("use-cache")];
    static IGNORE_CACHE: [CacheGate; 1] =
        [CacheGate { input: "ignore-cache", off_when_true: true, off_value: Some(composer_ignores_cache) }];
    match name {
        "actions/setup-node"
        | "actions/setup-python"
        | "actions/setup-java"
        | "actions/setup-dotnet"
        | "actions/setup-go"
        | "jdx/mise-action"
        | "jdx/aube-action"
        | "actions-rust-lang/setup-rust-toolchain"
        | "pnpm/setup"
        | "pnpm/action-setup"
        | "graalvm/setup-graalvm" => &CACHE,
        "docker/setup-buildx-action" => &CACHE_BINARY,
        "ruby/setup-ruby" => &BUNDLER_CACHE,
        "astral-sh/setup-uv" => &ENABLE_CACHE,
        "swatinem/rust-cache" => &LOOKUP_ONLY,
        "gradle/actions/setup-gradle" | "gradle/gradle-build-action" => &CACHE_DISABLED,
        "docker/build-push-action" => &CACHE_FROM,
        "pyo3/maturin-action" => &SCCACHE,
        "oven-sh/setup-bun" => &NO_CACHE,
        "mlugg/setup-zig" => &USE_CACHE,
        "ramsey/composer-install" => &IGNORE_CACHE,
        _ => &[],
    }
}

/// `publishingReason`: why the steps publish something, or "".
fn publishing_reason(steps: &[&Step]) -> String {
    for s in steps {
        match &s.exec {
            Some(Exec::Action(e)) => {
                let Some(uses) = &e.uses else { continue };
                let u = UsesRef::parse(&uses.value);
                let name = go_to_lower(&u.canonical_name());
                if u.kind == UsesKind::Action
                    && PUBLISHING_ACTIONS.iter().any(|p| name == *p || name.starts_with(&format!("{p}/")))
                {
                    return format!("the job publishes with {name}");
                }
                if u.kind == UsesKind::Action && name == "docker/build-push-action" && build_push_pushes(e) {
                    return "the job pushes an image".to_string();
                }
            }
            Some(Exec::Run(e)) => {
                if let Some(r) = &e.run
                    && let Some(m) = PUBLISH_COMMAND_RE.find(&r.value)
                {
                    return format!("the job runs \"{}\"", m.as_str().split_whitespace().collect::<Vec<_>>().join(" "));
                }
            }
            _ => {}
        }
    }
    String::new()
}

/// `buildPushPushes`: a use of docker/build-push-action may push the image. A non-empty "outputs" decides alone when
/// it is set: it pushes with "type=registry" or "push=true". Without "outputs", "push" decides: anything but a false
/// value pushes, and the default is false.
fn build_push_pushes(a: &ExecAction) -> bool {
    if let Some(out) = action_input(a, "outputs")
        && !trim(out).is_empty()
    {
        return BUILD_OUTPUT_PUSH_RE.is_match(out) || build_output_may_change(out);
    }
    let v = trim(action_input(a, "push").unwrap_or_default());
    !v.is_empty() && !is_false_literal(v)
}

/// `outputExprRe`: an expression in the outputs of a build. It spans lines, as an expression in a block scalar may.
static OUTPUT_EXPR_RE: LazyLock<Regex> = LazyLock::new(|| Regex::new(r"(?s)\$\{\{.*?\}\}").unwrap());

/// `buildOutputMayChange`: an expression in "outputs" can change what the output does: it is the whole field, or in
/// a key, or in the value of "type" or "push".
fn build_output_may_change(out: &str) -> bool {
    if !out.contains("${{") {
        return false;
    }
    let out = OUTPUT_EXPR_RE.replace_all(out, "\x00");
    for f in out.split([',', '\n']).filter(|f| !f.is_empty()) {
        let f = trim(f).trim_matches(['"', '\'']);
        if !f.contains('\x00') {
            continue;
        }
        let (key, val, ok) = match f.split_once('=') {
            Some((k, v)) => (k, v, true),
            None => (f, "", false),
        };
        let key = go_to_lower(trim(key));
        if !ok || key.contains('\x00') || (key == "type" || key == "push") && val.contains('\x00') {
            return true;
        }
    }
    false
}

/// `buildOutputPushRe`: the options of the "outputs" of docker/build-push-action which push the image.
static BUILD_OUTPUT_PUSH_RE: LazyLock<Regex> =
    LazyLock::new(|| Regex::new(r#"(?i)(?:^|[\t\n\f\r ,"'])(?:type=registry|push=true)(?:[\t\n\f\r ,"']|$)"#).unwrap());

/// `callerJob`: completes "on the job" for the metadata of an action, which has no job of its own.
fn caller_job(w: &Workflow) -> &'static str {
    if w.action.is_some() { " that calls this action" } else { "" }
}

impl Pass for RuleCachePoisoning {
    fn visit_workflow_pre(&mut self, n: &Workflow) -> VisitResult {
        self.release_why.clear();
        self.privileged.clear();
        self.tag_only = false;
        self.scenarios.clear();
        self.event_scenarios.clear();
        self.loose = self.base.pedantic(ID);
        for e in n.on.iter().flatten() {
            let name = e.event_name();
            if PRIVILEGED_TRIGGERS.contains(&name) && self.privileged.is_empty() {
                self.privileged = name.to_string();
            }
        }
        match &n.action {
            None => {
                let (why, sc) = release_trigger(n.on.iter().flatten(), self.loose);
                if !why.is_empty() {
                    self.release_why = format!("the workflow {why}");
                    self.tag_only = !sc.iter().any(|s| s.get("event_name").is_some_and(|e| e == "release"));
                    self.scenarios = sc;
                }
                self.event_scenarios = event_scenarios(n.on.iter().flatten());
            }
            Some(a) => {
                if let Some(c) = a.callers.as_deref().filter(|c| c.known()) {
                    // The action runs in the context of the workflow which calls it. A caller which releases is
                    // enough: a cache restored there ends up in the published artifacts.
                    for cl in &c.callers {
                        let (why, sc) = release_trigger(&cl.events, self.loose);
                        if !why.is_empty() {
                            if self.release_why.is_empty() {
                                self.release_why = format!("{} {why} and calls this action", cl.describe());
                            }
                            self.scenarios.extend(sc);
                        }
                        self.event_scenarios.extend(event_scenarios(&cl.events));
                    }
                }
            }
        }
        if !rule_enabled(&self.base, ID) {
            return Ok(());
        }
        if !self.privileged.is_empty() {
            self.check_write(n.cache_mode.as_ref());
        }
        for j in n.jobs.iter().flat_map(|m| m.values()) {
            self.check_job(n, j);
        }
        Ok(())
    }
}

impl Rule for RuleCachePoisoning {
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
    action: ActionScope::CallerDependent,
    action_except: &[],
    new: |env| vec![Box::new(RuleCachePoisoning::new(env.project_root.unwrap_or_default()))],
};

#[cfg(test)]
mod tests;
