//! The actions that run what is in the workspace (untrusted_workspace_actions.go). After a checkout of the code of a
//! pull request in a privileged workflow, a step of one of them is "a step that runs it", like `make` or `npm ci` in
//! a `run:` step.
//!
//! Sources: poutine (`build_github_actions` of untrusted_checkout_exec.rego), CodeQL (`poisonableActionsDataModel` of
//! poisonable_steps.yml) and the LOTP catalog that both cite. An action is listed when it runs a tool on the files of
//! the repository: a build, a linter with the plugins and the configuration of the repository, an installer that runs
//! the scripts of a package. The entries with a gate say which input makes the action run the workspace.

use std::collections::HashMap;
use std::sync::LazyLock;

use jactionlint_core::gofmt::{go_equal_fold, go_to_lower};
use jactionlint_workflow::ast::ExecAction;
use jactionlint_workflow::uses::UsesRef;
use regex::Regex;

use super::conditions::go_space;
use crate::support::posture::action_input;

type Gate = fn(&ExecAction) -> bool;

/// `workspaceAction`: an action that runs the workspace, and when.
#[derive(Clone, Copy, Default)]
struct WorkspaceAction {
    /// Whether this use of the action runs the workspace, `None` for every use.
    gate: Option<Gate>,
    /// The entry also covers the actions below it (`oxsecurity/megalinter/flavors/python`).
    prefix: bool,
}

impl WorkspaceAction {
    fn runs(&self, e: &ExecAction) -> bool {
        self.gate.is_none_or(|g| g(e))
    }
}

/// `inputIsTrue`: the input of the step is the literal true.
fn input_is_true(e: &ExecAction, name: &str) -> bool {
    action_input(e, name).is_some_and(|v| go_equal_fold(v, "true"))
}

/// A value that is one expression and nothing else: what it is is not known.
fn whole_expression(v: &str) -> bool {
    v.starts_with("${{") && v.ends_with("}}") && v.matches("${{").count() == 1
}

fn runs_args(e: &ExecAction) -> bool {
    match action_input(e, "args") {
        Some(v) if !v.is_empty() && !whole_expression(v) => !input_is_true(e, "install-only"),
        _ => false, // nothing to run, or not known
    }
}

fn runs_gradle(e: &ExecAction) -> bool {
    // only with `arguments` does the action run gradle (the build script is code); without it, it prepares a later step
    action_input(e, "arguments").is_some_and(|v| !v.is_empty() && !whole_expression(v))
}

/// `workspaceActions`: the actions by lower case name (owner/repo[/path]).
static WORKSPACE_ACTIONS: LazyLock<HashMap<String, WorkspaceAction>> = LazyLock::new(|| {
    let mut m: HashMap<String, WorkspaceAction> = HashMap::new();
    let always = |m: &mut HashMap<String, WorkspaceAction>, names: &[&str]| {
        for n in names {
            m.insert(go_to_lower(n), WorkspaceAction::default());
        }
    };
    let family = |m: &mut HashMap<String, WorkspaceAction>, names: &[&str]| {
        for n in names {
            m.insert(go_to_lower(n), WorkspaceAction { gate: None, prefix: true });
        }
    };
    let gated = |m: &mut HashMap<String, WorkspaceAction>, name: &str, gate: Gate| {
        m.insert(go_to_lower(name), WorkspaceAction { gate: Some(gate), prefix: false });
    };

    // the actions of the first version of the rule
    always(&mut m, &["github/codeql-action/autobuild", "github/codeql-action/analyze", "pre-commit/action"]);
    // golangci-lint runs the linters and the plugins of the repository unless install-only is true
    gated(&mut m, "golangci/golangci-lint-action", |e| !input_is_true(e, "install-only"));

    // linters and checkers with the configuration, the plugins and the custom checks of the repository
    family(&mut m, &["oxsecurity/megalinter", "super-linter/super-linter", "github/super-linter"]);
    always(
        &mut m,
        &[
            "bridgecrewio/checkov-action",
            "trunk-io/trunk-action",
            "sonarsource/sonarcloud-github-action",
            "sonarsource/sonarqube-scan-action",
            "errata-ai/vale-action",
            "gaurav-nelson/github-action-vale-lint",
            "php-actions/phpstan",
            "actions-hub/stylelint",
            "reviewdog/action-eslint",
            "reviewdog/action-rubocop",
            "reviewdog/action-tflint",
            "reviewdog/action-flake8",
            "reviewdog/action-stylelint",
            "reviewdog/action-golangci-lint",
            "reviewdog/action-mypy",
            "stefanoeb/eslint-action",
            "tj-actions/eslint-changed-files",
            "sibiraj-s/action-eslint",
            "tinovyatkin/action-eslint",
            "bradennapier/eslint-plus-action",
            "catchen/eslint-suggestion-action",
            "icrawl/action-eslint",
            "ninosaurus/eslint-check",
            "andrewmcodes-archive/rubocop-linter-action",
            "gimenete/rubocop-action",
            "r7kamura/rubocop-todo-corrector",
            "devops-infra/action-tflint",
            "ricardochaves/python-lint",
            "jpetrucciani/mypy-check",
            "sunnysid3up/python-linter",
            "tsuyoshicho/action-mypy",
            // pre-commit runs the hooks of the configuration of the repository
            "dbt-checkpoint/dbt-checkpoint",
            "cloudposse/github-action-pre-commit",
        ],
    );

    // builds and installers: build scripts, build.rs, setup.py, the scripts of a package, the providers of a
    // terraform configuration
    always(
        &mut m,
        &[
            "dflook/terraform-plan",
            "dflook/terraform-apply",
            "dflook/tofu-plan",
            "dflook/tofu-apply",
            "op5dev/tf-via-pr",
            "actions-rs/cargo",
            "js-devtools/npm-publish", // npm publish runs prepublishOnly and prepack
            "hynek/build-and-inspect-python-package",
            "pypa/cibuildwheel",
            "pyo3/maturin-action",
            "qcastel/github-actions-maven",
            "qcastel/github-actions-maven-release",
            "samuelmeuli/action-maven-publish",
            "lucafeger/action-maven-cli",
            "mhausenblas/mkdocs-deploy-gh-pages",
            "athackst/mkdocs-simple-plugin",
            "mvs-telecom/publish-nuget",
            "brettcannon/pip-secure-install",
            "bsfishy/pip-action",
        ],
    );
    m.insert("qcastel/github-actions-maven".to_string(), WorkspaceAction { gate: None, prefix: true }); // actions/maven is a path below it

    // actions that run the workspace for some of their inputs
    gated(&mut m, "ruby/setup-ruby", |e| input_is_true(e, "bundler-cache")); // bundle install: the Gemfile is Ruby
    gated(&mut m, "actions/setup-node", |e| {
        // cache: runs npm, yarn or pnpm in the workspace to find the cache, and `yarnPath` of .yarnrc.yml is a script
        action_input(e, "cache")
            .is_some_and(|v| matches!(go_to_lower(v.trim_matches(go_space)).as_str(), "npm" | "yarn" | "pnpm"))
    });
    gated(&mut m, "docker/build-push-action", |e| {
        // the default context is the git context of the repository, not the workspace: a path runs its Dockerfile. With
        // a remote context, buildx reads a Dockerfile given by an absolute path from the runner (LoadInputs of
        // build/opt.go), so `file: ${{ github.workspace }}/pr/Dockerfile` runs one of the workspace too
        action_input(e, "context").is_some_and(context_is_workspace)
            || action_input(e, "file").is_some_and(|v| {
                let v = v.trim_matches(go_space);
                RE_WORKSPACE_PREFIX.find(v).is_some_and(|m| !v[m.end()..].contains("${{"))
            })
    });
    gated(&mut m, "goreleaser/goreleaser-action", |e| {
        // goreleaser release and build run the hooks of .goreleaser.yaml; check and --version do not
        if !runs_args(e) {
            return false;
        }
        let v = go_to_lower(action_input(e, "args").unwrap_or(""));
        v.split_whitespace().any(|w| matches!(w, "release" | "build" | "r" | "b"))
    });
    // mage runs `mage ${args}` unless install-only is true: without arguments it runs the default target of magefile.go
    gated(&mut m, "magefile/mage-action", |e| !input_is_true(e, "install-only"));
    gated(&mut m, "gradle/gradle-build-action", runs_gradle);
    // setup-gradle up to v3 is the same entrypoint and runs gradle with `arguments` (deprecated); v4 and later refuse
    // the input, so a workflow that sets it runs an older release
    gated(&mut m, "gradle/actions/setup-gradle", runs_gradle);
    gated(&mut m, "cypress-io/github-action", |e| {
        // it installs the dependencies (npm ci, with their scripts) and runs cypress, which executes cypress.config.js
        let install = action_input(e, "install");
        let run_tests = action_input(e, "runtests");
        if !(install.is_some_and(|v| go_equal_fold(v, "false")) && run_tests.is_some_and(|v| go_equal_fold(v, "false")))
        {
            return true;
        }
        // the build, the server and the command run what is in the workspace whatever install and runTests say
        ["build", "start", "start-windows", "command"]
            .iter()
            .any(|n| action_input(e, n).is_some_and(|v| !v.trim_matches(go_space).is_empty()))
    });
    m
});

/// `workspaceActionRuns`: the step runs an action that runs what is in the workspace, for its inputs.
pub fn workspace_action_runs(e: &ExecAction, u: &UsesRef) -> bool {
    let name = go_to_lower(&u.canonical_name());
    if WORKSPACE_ACTIONS.get(&name).is_some_and(|a| a.runs(e)) {
        return true;
    }
    // an action below a family: oxsecurity/megalinter/flavors/python
    let b = name.as_bytes();
    for i in (1..b.len()).rev() {
        if b[i] != b'/' {
            continue;
        }
        if WORKSPACE_ACTIONS.get(&name[..i]).is_some_and(|a| a.prefix && a.runs(e)) {
            return true;
        }
    }
    false
}

/// The inputs that name the directory of the workspace an action runs on, for the actions of [`WORKSPACE_ACTIONS`]
/// that have one. The others run on the root of the workspace.
const DIR_INPUTS: &[(&str, &[&str])] = &[
    ("docker/build-push-action", &["context", "file"]),
    ("golangci/golangci-lint-action", &["working-directory"]),
    ("github/codeql-action/autobuild", &["working-directory"]),
    ("cypress-io/github-action", &["working-directory"]),
    ("goreleaser/goreleaser-action", &["workdir"]),
    ("magefile/mage-action", &["workdir"]),
    ("gradle/gradle-build-action", &["build-root-directory"]),
    ("pyo3/maturin-action", &["working-directory"]),
    ("pypa/cibuildwheel", &["package-dir"]),
    ("dflook/terraform-plan", &["path"]),
    ("dflook/terraform-apply", &["path"]),
    ("dflook/tofu-plan", &["path"]),
    ("dflook/tofu-apply", &["path"]),
];

/// The directories of the workspace, relative to its root, that the step of an action of [`WORKSPACE_ACTIONS`] runs
/// what it finds in, as its inputs name them (`context: ./pr` of docker/build-push-action, or its `file:
/// pr/Dockerfile`, which is the directory of the file). A value with an expression, an absolute path or one out of
/// the workspace names none. v2 does not read them.
pub fn workspace_action_dirs(e: &ExecAction, u: &UsesRef) -> Vec<String> {
    let name = go_to_lower(&u.canonical_name());
    let Some((_, inputs)) = DIR_INPUTS.iter().find(|(n, _)| *n == name) else { return Vec::new() };
    let mut out = Vec::new();
    for input in *inputs {
        let Some(v) = action_input(e, input) else { continue };
        let mut v = v.trim_matches(go_space).replace('\\', "/");
        if let Some(m) = RE_WORKSPACE_PREFIX.find(&v) {
            v = format!(".{}", &v[m.end()..]);
        }
        if let Some(rest) = v.strip_prefix("cwd://") {
            v = rest.to_string();
        }
        if v.contains("${{") || v.starts_with(['/', '~', '$']) || v.contains("://") {
            continue;
        }
        let mut parts: Vec<&str> = Vec::new();
        let mut out_of = false;
        for p in v.split('/') {
            match p {
                "" | "." => {}
                ".." => out_of |= parts.pop().is_none(),
                _ => parts.push(p),
            }
        }
        if out_of {
            continue;
        }
        if *input == "file" {
            parts.pop(); // the directory of the Dockerfile
        }
        out.push(parts.join("/"));
    }
    out
}

static RE_WORKSPACE_PREFIX: LazyLock<Regex> =
    LazyLock::new(|| Regex::new(r"(?i)^\$\{\{[\t\n\f\r ]*github\.workspace[\t\n\f\r ]*\}\}").unwrap());

/// `contextIsWorkspace`: a build context of docker/build-push-action is a path of the workspace: a relative path,
/// the workspace itself (`${{ github.workspace }}`) or the local context of buildx (`cwd://`). The default (no
/// context) is the remote context of the triggering ref, and so are `{{defaultContext}}`, URLs, `github.com/...` and
/// `ssh` contexts. An expression that is not known is not counted.
fn context_is_workspace(v: &str) -> bool {
    let v = v.trim_matches(go_space);
    if let Some(m) = RE_WORKSPACE_PREFIX.find(v) {
        return !v[m.end()..].contains("${{"); // the workspace and a path below it
    }
    if v.is_empty() || v.contains("${{") || v.contains("{{") {
        return false;
    }
    let lower = go_to_lower(v);
    if lower.starts_with("cwd://") {
        return true;
    }
    !(v.contains("://") || v.starts_with("git@") || lower.starts_with("github.com/"))
}
