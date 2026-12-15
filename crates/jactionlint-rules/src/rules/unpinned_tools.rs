//! The port of rule_unpinned_tools.go: tools that are installed without an exact version.

use std::sync::LazyLock;

use jactionlint_core::gofmt::{go_quote, go_to_lower};
use jactionlint_shell::runscript::{Command, Install, KIND_DYNAMIC, KIND_PATH, KIND_REGISTRY, Package};
use jactionlint_workflow::ast::{Exec, ExecAction, ExecRun, Job, Pos, Step, Workflow, go_space};
use jactionlint_workflow::uses::{UsesKind, UsesRef};
use regex::Regex;

use crate::pass::{Pass, VisitResult};
use crate::rule::{ActionScope, Rule, RuleBase, RuleFactory};
use crate::support::helpers::quote;
use crate::support::helpers::rule_enabled;
use crate::support::run_context::RunContext;

/// `floatingToolAction`: an action that downloads a tool at run time and uses the newest release of it unless a
/// version is asked for. Pinning the action itself does not pin the tool.
struct FloatingToolAction {
    /// The canonical (lower case) name of the action.
    action: &'static str,
    /// The input that selects the version of the tool.
    input: &'static str,
    /// The values of the input (compared in lower case) that select the newest release. The newest release is also
    /// selected when the input is not set, because it is the default of the action.
    floating: &'static [&'static str],
    /// Other inputs that fix the version when they are set (a file with the versions).
    pinning_inputs: &'static [&'static str],
    /// Pedantic entries are reported only with the option pedantic.
    pedantic: bool,
}

/// `floatingToolActions`: the actions known to install the newest version of a tool by default. The ones from zizmor
/// are in the default tier, the ones checked in the action.yml of the action are in the pedantic tier because zizmor
/// does not report them. rule_unpinned_tools.go names the source of each entry.
const FLOATING_TOOL_ACTIONS: &[FloatingToolAction] = &[
    FloatingToolAction {
        action: "aquasecurity/setup-trivy",
        input: "version",
        floating: &["latest"],
        pinning_inputs: &[],
        pedantic: false,
    },
    FloatingToolAction {
        action: "1password/load-secrets-action",
        input: "version",
        floating: &["latest"],
        pinning_inputs: &[],
        pedantic: false,
    },
    FloatingToolAction {
        action: "extractions/setup-just",
        input: "just-version",
        floating: &["*"],
        pinning_inputs: &[],
        pedantic: false,
    },
    FloatingToolAction {
        action: "extractions/setup-crate",
        input: "version",
        floating: &["*"],
        pinning_inputs: &[],
        pedantic: false,
    },
    FloatingToolAction {
        action: "hashicorp/setup-terraform",
        input: "terraform_version",
        floating: &["latest"],
        pinning_inputs: &[],
        pedantic: true,
    },
    FloatingToolAction {
        action: "azure/setup-kubectl",
        input: "version",
        floating: &["latest"],
        pinning_inputs: &[],
        pedantic: true,
    },
    FloatingToolAction {
        action: "azure/setup-helm",
        input: "version",
        floating: &["latest"],
        pinning_inputs: &["version-file"],
        pedantic: true,
    },
];

/// `RuleUnpinnedTools`: `uses:` steps of the actions in [`FLOATING_TOOL_ACTIONS`] that install the newest version of
/// their tool because no version is set or the version is "latest", and, with the option pedantic, `run:` steps
/// that install or run a tool without an exact version.
pub struct RuleUnpinnedTools {
    base: RuleBase,
    ctx: RunContext,
}

impl RuleUnpinnedTools {
    pub fn new() -> RuleUnpinnedTools {
        RuleUnpinnedTools {
            base: RuleBase::new(
                "unpinned-tools",
                "Checks for tools installed without an exact version at \"uses:\" and \"run:\"",
            ),
            ctx: RunContext::default(),
        }
    }

    fn check_action(&mut self, e: &ExecAction) {
        let Some(uses) = &e.uses else { return };
        if uses.contains_expression() {
            return;
        }
        let u = UsesRef::parse(&uses.value);
        if u.kind != UsesKind::Action {
            return;
        }
        let name = u.canonical_name();
        let Some(t) = FLOATING_TOOL_ACTIONS.iter().find(|t| t.action == name) else { return };
        let report = |base: &mut RuleBase, pos: Pos, msg: String| {
            if !t.pedantic || base.pedantic("unpinned-tools") {
                base.error_id_at("unpinned-tools", pos, msg);
            }
        };
        if pinned_by_other_input(e, t) {
            return;
        }
        let input = e.inputs.as_ref().and_then(|i| i.get(t.input));
        match input {
            // the input may be in a "with:" which is an expression
            None if e.inputs_unknown() => {}
            None => report(
                &mut self.base,
                uses.pos,
                format!(
                    "action {} installs the newest version of its tool because the input {} is not set. set {} to an exact version",
                    go_quote(&uses.value),
                    go_quote(t.input),
                    go_quote(t.input)
                ),
            ),
            // the value is not known; it may well be an exact version
            Some(i) if i.value.contains_expression() => {}
            Some(i) => {
                let v = go_to_lower(i.value.value.trim_matches(go_space));
                for f in t.floating {
                    if v == *f {
                        report(
                            &mut self.base,
                            i.value.pos,
                            format!(
                                "input {} of action {} selects the newest version of its tool with {}. set it to an exact version",
                                go_quote(t.input),
                                go_quote(&uses.value),
                                go_quote(&i.value.value)
                            ),
                        );
                    }
                }
            }
        }
    }

    fn check_run(&mut self, run: &ExecRun) {
        let Some(a) = self.ctx.script(Some(run)) else { return };
        for c in &a.script.commands {
            let Some(in_) = c.installs() else { continue };
            if !unpinned_tool_install(c, in_) {
                continue;
            }
            let mut names: Vec<&str> = in_
                .packages
                .iter()
                .filter(|p| {
                    !(p.pinned
                        || pinned_by_version(c, p)
                        || p.dynamic
                        || p.local
                        || p.kind == KIND_PATH
                        || p.kind == KIND_DYNAMIC
                        || p.spec.is_empty())
                })
                .map(|p| p.spec.as_str())
                .collect();
            if names.is_empty() {
                continue;
            }
            names.sort_unstable();
            let (start, end) = a.command_range(c);
            if self.base.pedantic("unpinned-tools") {
                let e = self.base.error_id_at(
                    "unpinned-tools",
                    start,
                    format!(
                        "{} installed without an exact version, so every run may fetch a different release. pin {}",
                        plural(&names),
                        pin_example(in_.ecosystem)
                    ),
                );
                e.end_line = end.line;
                e.end_column = end.col;
            }
        }
    }
}

impl Default for RuleUnpinnedTools {
    fn default() -> RuleUnpinnedTools {
        RuleUnpinnedTools::new()
    }
}

fn pinned_by_other_input(e: &ExecAction, t: &FloatingToolAction) -> bool {
    t.pinning_inputs
        .iter()
        .any(|n| e.inputs.as_ref().and_then(|i| i.get(*n)).is_some_and(|i| !i.value.value.is_empty()))
}

fn plural(names: &[&str]) -> String {
    if names.len() == 1 {
        return format!("tool {} is", quote(names[0]));
    }
    let q: Vec<String> = names.iter().map(|n| quote(n)).collect();
    format!("tools {} are", q.join(", "))
}

fn pin_example(ecosystem: &str) -> &'static str {
    match ecosystem {
        "pypi" => "it with `==`, for example `tool==1.2.3`",
        "crates" => "it with `--version`, for example `--version 1.2.3`",
        "go" => "it with a version, for example `tool@v1.2.3`",
        _ => "it with a version, for example `tool@1.2.3`",
    }
}

/// `unpinnedToolInstall`: the command fetches a tool from a registry, which is what the rule is about: installations
/// of tools and one-shot runs. Installing the packages of a project (`npm install`, `pip install -r`) is the business
/// of the lock file, see unlocked-install.
fn unpinned_tool_install(c: &Command, in_: &Install) -> bool {
    match in_.ecosystem {
        "pypi" | "crates" => true,
        // `go get` adds a dependency to go.mod, which go.sum binds
        "go" => in_.verb == "install",
        "npm" => {
            if !in_.run {
                return in_.global;
            }
            // `npx tsc` runs the binary of the project when there is one. Only the forms that ask for a download
            // (npx -y, dlx) are known to fetch. `npm exec`, `npm x` and `bun x` are the same as npx and bunx.
            let mut local_first = c.tool == "npx"
                || c.tool == "bunx"
                || (c.tool == "npm" && (in_.verb == "exec" || in_.verb == "x"))
                || (c.tool == "bun" && in_.verb == "x");
            if c.tool == "aubx" || c.tool == "aube" {
                // `aube dlx` and `aubx` use the binary of the project when the argument is a bare name and install
                // the package when it has a version or a tag (`aubx tsc@latest`) or `-p` names it. A `jsr:` or `npm:`
                // spec is not a bare name either: no binary of the project is called `npm:cowsay`
                local_first = !in_
                    .packages
                    .iter()
                    .any(|p| !p.version.is_empty() || p.kind != KIND_REGISTRY || has_registry_prefix(&p.spec));
            }
            !local_first || c.has_flag(&["-y", "--yes", "-p", "--package"])
        }
        _ => false,
    }
}

static RE_VERSION_LIKE: LazyLock<Regex> =
    LazyLock::new(|| Regex::new(r"^v?[0-9]+(\.[0-9]+)+([A-Za-z0-9.+-]*)$").unwrap());

/// `pinnedByVersion`: a package names a version that is exact although the analyzer does not read it as such: `uvx
/// tool@1.2.3` (the analyzer reads `==`), and the Go versions that are not semantic versions (tags such as
/// staticcheck@2025.1.1).
fn pinned_by_version(c: &Command, p: &Package) -> bool {
    if c.tool == "uvx" || c.tool == "uv" {
        return p.spec.rfind('@').is_some_and(|i| i > 0 && RE_VERSION_LIKE.is_match(&p.spec[i + 1..]));
    }
    if c.tool == "go" {
        return RE_VERSION_LIKE.is_match(&p.version);
    }
    false
}

/// `hasRegistryPrefix`: the spec of a package starts with `jsr:` or `npm:`, which the analyzer strips to read the
/// name but which `aube dlx` does not take for the name of a binary of the project.
fn has_registry_prefix(spec: &str) -> bool {
    spec.starts_with("jsr:") || spec.starts_with("npm:")
}

impl Pass for RuleUnpinnedTools {
    fn visit_workflow_pre(&mut self, n: &Workflow) -> VisitResult {
        self.ctx.enter_workflow(n);
        Ok(())
    }

    fn visit_job_pre(&mut self, n: &Job) -> VisitResult {
        self.ctx.enter_job(n);
        Ok(())
    }

    fn visit_job_post(&mut self, _n: &Job) -> VisitResult {
        self.ctx.leave_job();
        Ok(())
    }

    fn visit_step(&mut self, n: &Step) -> VisitResult {
        match &n.exec {
            Some(Exec::Action(e)) => self.check_action(e),
            Some(Exec::Run(e)) => self.check_run(e),
            _ => {}
        }
        Ok(())
    }
}

impl Rule for RuleUnpinnedTools {
    fn base(&self) -> &RuleBase {
        &self.base
    }
    fn base_mut(&mut self) -> &mut RuleBase {
        &mut self.base
    }
}

/// The factory of the rule, which `rule::PORTED` lists.
pub static FACTORY: RuleFactory = RuleFactory {
    name: "unpinned-tools",
    ids: &["unpinned-tools"],
    action: ActionScope::Applies,
    action_except: &[],
    new: |env| {
        if !rule_enabled(env.config.as_deref(), "unpinned-tools") {
            return vec![];
        }
        vec![Box::new(RuleUnpinnedTools::new())]
    },
};

#[cfg(test)]
mod tests {
    use super::super::download_util::testing::{DEFAULT_PROFILE, download_workflow, lines, lint};
    use super::*;

    const PEDANTIC: &str = "rules:\n  unpinned-tools:\n    pedantic: true\n";

    fn action(uses: &str, with: &str) -> String {
        format!("on: push\njobs:\n  a:\n    runs-on: ubuntu-latest\n    steps:\n      - uses: {uses}\n{with}")
    }

    #[test]
    fn actions() {
        let tests: Vec<(String, Option<&str>, &[usize])> = vec![
            (action("aquasecurity/setup-trivy@v0.2.2", ""), Some(DEFAULT_PROFILE), &[6]),
            (action("aquasecurity/setup-trivy@v0.2.2", "        with:\n          version: latest\n"), None, &[8]),
            (action("aquasecurity/setup-trivy@v0.2.2", "        with:\n          version: v0.57.1\n"), None, &[]),
            (
                action("aquasecurity/setup-trivy@v0.2.2", "        with:\n          version: ${{ inputs.v }}\n"),
                None,
                &[],
            ),
            (action("aquasecurity/setup-trivy@v0.2.2", "        with: ${{ fromJSON(inputs.w) }}\n"), None, &[]),
            (action("hashicorp/setup-terraform@v3", ""), None, &[]),
            (action("hashicorp/setup-terraform@v3", ""), Some(PEDANTIC), &[6]),
            (
                action("azure/setup-helm@v4", "        with:\n          version-file: .tool-versions\n"),
                Some(PEDANTIC),
                &[],
            ),
            (action("extractions/setup-just@v2", "        with:\n          just-version: '*'\n"), None, &[8]),
        ];
        for (src, cfg, want) in &tests {
            assert_eq!(lines(&lint(&FACTORY, src, *cfg), "unpinned-tools"), *want, "{src}");
        }
    }

    #[test]
    fn scripts() {
        let tests: &[(&str, &[usize])] = &[
            ("pip install ruff", &[7]),
            ("pip install ruff==0.6.0", &[]),
            ("cargo install cargo-deny", &[7]),
            ("cargo install cargo-deny --version 0.16.1", &[]),
            ("go install golang.org/x/tools/cmd/goimports@latest", &[7]),
            ("go install honnef.co/go/tools/cmd/staticcheck@2025.1.1", &[]),
            ("npm install -g typescript", &[7]),
            ("npm install typescript", &[]),
            ("npx tsc", &[]),
            ("npx -y cowsay", &[7]),
            ("uvx ruff@0.6.0 check", &[]),
        ];
        for (script, want) in tests {
            assert_eq!(
                lines(&lint(&FACTORY, &download_workflow(script), Some(PEDANTIC)), "unpinned-tools"),
                *want,
                "{script}"
            );
            assert!(lint(&FACTORY, &download_workflow(script), None).is_empty(), "{script}");
        }
    }

    #[test]
    fn message_lists_the_tools() {
        let errs = lint(&FACTORY, &download_workflow("pip install ruff black"), Some(PEDANTIC));
        assert_eq!(
            errs[0].message,
            "tools \"black\", \"ruff\" are installed without an exact version, so every run may fetch a different release. pin it with `==`, for example `tool==1.2.3`"
        );
    }
}
