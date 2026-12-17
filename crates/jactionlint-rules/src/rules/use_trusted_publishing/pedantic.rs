//! The port of rule_use_trusted_publishing_pedantic.go: the pedantic findings of use-trusted-publishing are about
//! how a job that does use trusted publishing is built (zizmor#1968, #237 and #938). Trusted publishing replaces a
//! stored token with an OIDC token that the job asks for, so whatever runs in the job while it holds
//! "id-token: write" can ask for it as well and publish.
//!
//!   - A job that publishes with the OIDC token and also checks out the repository and builds it lets all of that
//!     code, and the code of every dependency, publish. Not reported for cargo and `rubygems/release-gem`, whose
//!     publish builds the package itself.
//!   - A job that publishes with the OIDC token and has no `environment:`.
//!   - `pypa/gh-action-pypi-publish` and `rubygems/release-gem` with `attestations: false`.

use jactionlint_shell::runscript::{self, Command};
use jactionlint_workflow::ast::{Exec, ExecAction, ExecRun, Job, Pos, Step};
use jactionlint_workflow::uses::{UsesKind, UsesRef};

use super::{
    POWER_SHELL_NO_PUBLISH_RE, POWER_SHELL_PUBLISHES, POWER_SHELL_TOKEN_RE, RuleUseTrustedPublishing, Scope,
    default_or_public_repository, expressions_of, power_shell_lines, publish_command, trusted_publishing,
};
use crate::rule::RuleBase;
use crate::rules::taint::{GoRe, go_regex, quote, trim_space};
use crate::support::posture::{action_input, flatten_steps, is_false_literal};
use crate::support::run_context::script_origin;

/// `oidcPublishActions`: the actions that publish, or get the credential to publish, with the OIDC token of the
/// job: the ecosystem, whether it cannot be separated from a build, and whether the step uses trusted publishing.
fn oidc_publish_action(name: &str, e: &ExecAction) -> Option<(&'static str, bool, bool)> {
    match name {
        "pypa/gh-action-pypi-publish" => {
            let trusted = action_input(e, "password").is_none_or(str::is_empty)
                && default_or_public_repository(e, &["repository-url", "repository_url"]);
            Some(("pypi", false, trusted))
        }
        "rubygems/release-gem" => {
            let trusted = action_input(e, "setup-trusted-publisher")
                .is_none_or(|v| !jactionlint_core::gofmt::go_equal_fold(v, "false"));
            Some(("rubygems", true, trusted))
        }
        "rust-lang/crates-io-auth-action" => Some(("crates", true, true)),
        "nuget/login" => Some(("nuget", false, true)),
        _ => None,
    }
}

/// `oidcBuildActions`: actions that build the project or install its dependencies. The input names the setting that
/// makes it do so, "" when it always does.
fn oidc_build_action(name: &str) -> Option<&'static str> {
    match name {
        "pypa/cibuildwheel"
        | "pyo3/maturin-action"
        | "docker/build-push-action"
        | "goreleaser/goreleaser-action"
        | "bahmutov/npm-install" => Some(""),
        "ruby/setup-ruby" => Some("bundler-cache"),
        "pnpm/action-setup" => Some("run_install"),
        _ => None,
    }
}

/// `publisherTools`: the packages that a publishing job installs to publish, which is not a build.
const PUBLISHER_TOOLS: &[&str] = &[
    "twine",
    "npm",
    "pnpm",
    "yarn",
    "bun",
    "corepack",
    "uv",
    "pip",
    "pipx",
    "poetry",
    "hatch",
    "flit",
    "pdm",
    "pkginfo",
    "packaging",
    "keyring",
    "id",
];

/// `psSeparatorRe`: separates the commands of a line of PowerShell.
static PS_SEPARATOR_RE: GoRe = GoRe::new(|| go_regex(r";|&&|\|\|"));

/// The state of the walk of the steps of a job: what the findings about a publish depend on.
struct JobWalk<'a> {
    base: &'a mut RuleBase,
    job: &'a Job,
    checked_out: bool,
    /// The first build step before the publish.
    build: String,
    reported_build: bool,
    reported_env: bool,
}

impl JobWalk<'_> {
    /// `reportOIDCPublish`: the findings about a step that publishes with the OIDC token, each once for the job.
    fn publish(&mut self, what: &str, pos: Pos, eco: &str, builds_itself: bool) {
        let (registry, _) = trusted_publishing(eco);
        if !self.reported_build && !builds_itself && self.checked_out && !self.build.is_empty() {
            self.reported_build = true;
            self.base.error_id_at(
                "use-trusted-publishing",
                pos,
                format!(
                    "{} publishes to {registry} with the OIDC token of the job (\"id-token: write\"), but the job also checks out the repository and runs {} before it, so that code and the code of its dependencies can use the token as well. build the package in another job without \"id-token: write\", pass it on as an artifact, and publish from a job that only downloads and publishes it",
                    quote(what),
                    quote(&self.build)
                ),
            );
        }
        if !self.reported_env && self.job.environment.is_none() {
            self.reported_env = true;
            self.base.error_id_at(
                "use-trusted-publishing",
                pos,
                format!(
                    "{} publishes to {registry} with the OIDC token of the job (\"id-token: write\"), and the job has no \"environment:\". tie the trusted publisher to an environment and add it to the job (with required reviewers if you can), so that a run that someone else started cannot publish on its own",
                    quote(what)
                ),
            );
        }
    }

    fn want_build(&self) -> bool {
        self.checked_out && self.build.is_empty()
    }
}

impl RuleUseTrustedPublishing {
    /// `checkJobPedantic`.
    pub(super) fn check_job_pedantic(&mut self, job: &Job) {
        if !self.base.pedantic("use-trusted-publishing")
            || !self.ctx.grants_id_token()
            || self.ctx.permissions_come_from_caller()
        {
            return;
        }
        let sc = Scope {
            ctx: &self.ctx,
            job: Some(job),
            root: self.root.as_deref(),
            wf_working_directory: self.wf_working_directory.as_ref(),
        };
        let mut w = JobWalk {
            base: &mut self.base,
            job,
            checked_out: false,
            build: String::new(),
            reported_build: false,
            reported_env: false,
        };
        // a `parallel:` group is flattened: its steps run in the same job
        for step in flatten_steps(job.steps.as_deref().unwrap_or_default()) {
            match &step.exec {
                Some(Exec::Action(e)) => {
                    let Some(uses) = &e.uses else { continue };
                    if uses.contains_expression() {
                        continue;
                    }
                    let u = UsesRef::parse(&uses.value);
                    if u.kind != UsesKind::Action {
                        continue;
                    }
                    let name = u.canonical_name();
                    if name == "actions/checkout" {
                        w.checked_out = true;
                    }
                    if let Some((eco, builds_itself, trusted)) = oidc_publish_action(&name, e) {
                        if !trusted {
                            continue;
                        }
                        attestations(w.base, &name, e);
                        w.publish(&uses.value, uses.pos, eco, builds_itself);
                        continue;
                    }
                    if let Some(input) = oidc_build_action(&name)
                        && w.build.is_empty()
                        && w.checked_out
                    {
                        if input.is_empty() {
                            w.build = format!("uses: {}", uses.value);
                        } else if let Some(v) = action_input(e, input)
                            && !is_false_literal(v)
                            && !v.is_empty()
                        {
                            w.build = format!("uses: {}", uses.value);
                        }
                    }
                }
                Some(Exec::Run(e)) => {
                    if e.run.is_none() {
                        continue;
                    }
                    let Some(a) = sc.ctx.script(Some(e)) else {
                        // the default shell of the Windows runners is pwsh: its scripts are read line by line, like
                        // the default check does
                        let shell = sc.ctx.shell_name(e);
                        if shell == "pwsh" || shell == "powershell" {
                            pedantic_power_shell(&mut w, &sc, step, e);
                        }
                        continue;
                    };
                    let s = &a.script;
                    for c in &s.commands {
                        if let Some((eco, cmd)) = publish_command(c, &|v| sc.registry_from_env(step, v)) {
                            if eco == "npm" && sc.npm_registry_is_private(step, s, c) {
                                continue;
                            }
                            // a long-lived credential: the default finding is about that
                            if !sc.credential_var(step, eco).is_empty() || !sc.credential_flag(c, eco).is_empty() {
                                continue;
                            }
                            let (start, _) = a.command_range(c);
                            w.publish(&cmd, start, eco, eco == "crates");
                            continue;
                        }
                        if w.want_build() && is_build_command(c) {
                            w.build = command_label(c);
                        }
                    }
                }
                _ => {}
            }
        }
    }
}

/// `pedanticPowerShell`: reads the lines of a PowerShell script: a publish command is reported like the default
/// check finds it, and a line with a build or install command sets the build. The commands of a line are walked in
/// order, split at `;`, `&&` and `||`.
fn pedantic_power_shell(w: &mut JobWalk<'_>, sc: &Scope<'_>, step: &Step, run: &ExecRun) {
    let Some(r) = &run.run else { return };
    let origin = script_origin(r, None);
    for (i, line) in power_shell_lines(&r.value).iter().enumerate() {
        let code = match line.find('#') {
            Some(j) => &line[..j],
            None => line.as_str(),
        };
        if trim_space(code).is_empty() {
            continue;
        }
        let mut start = 0;
        let segments: Vec<(usize, usize)> = PS_SEPARATOR_RE.find_iter(code).map(|m| (m.start(), m.end())).collect();
        for k in 0..=segments.len() {
            let end = segments.get(k).map_or(code.len(), |s| s.0);
            pedantic_power_shell_command(w, sc, step, code, start, end, &origin, i);
            if let Some(s) = segments.get(k) {
                start = s.1;
            }
        }
    }
}

/// `pedanticPowerShellCommand`: reads code[start:end], one command of line i: it is a publish, or it is a build.
#[allow(clippy::too_many_arguments)]
fn pedantic_power_shell_command(
    w: &mut JobWalk<'_>,
    sc: &Scope<'_>,
    step: &Step,
    code: &str,
    start: usize,
    end: usize,
    origin: &runscript::Origin<'_>,
    i: usize,
) {
    let text = &code[start..end];
    if trim_space(text).is_empty() {
        return;
    }
    if !POWER_SHELL_NO_PUBLISH_RE.is_match(text) {
        for (eco, cmd, re) in POWER_SHELL_PUBLISHES.iter() {
            let Some(loc) = re.find(text) else { continue };
            if !sc.credential_var(step, eco).is_empty()
                || POWER_SHELL_TOKEN_RE.is_match(text) && !sc.exchanged_token(&expressions_of(text))
            {
                return; // a long-lived credential: the default finding is about that
            }
            let pos = origin.map(i + 1, code[..start + loc.start()].chars().count() + 1);
            w.publish(cmd, Pos::new(pos.line, pos.col), eco, *eco == "crates");
            return;
        }
    }
    if w.want_build() {
        // A simple command reads the same in PowerShell and in bash, so the command goes through the analyzer of
        // bash and the decision of the bash path. Text that does not parse as a command is no build.
        if let Ok(s) = runscript::analyze(text, "bash") {
            for c in &s.commands {
                if is_build_command(c) {
                    w.build = command_label(c);
                    return;
                }
            }
        }
    }
}

/// `attestations`: reports `attestations: false` of an action that attests by default.
fn attestations(base: &mut RuleBase, name: &str, e: &ExecAction) {
    if name != "pypa/gh-action-pypi-publish" && name != "rubygems/release-gem" {
        return;
    }
    if !action_input(e, "attestations").is_some_and(is_false_literal) {
        return;
    }
    let (Some(i), Some(uses)) = (e.inputs.as_ref().and_then(|i| i.get("attestations")), &e.uses) else { return };
    base.error_id_at(
        "use-trusted-publishing",
        i.value.pos,
        format!(
            "action {} is told not to publish attestations (\"attestations: false\"), although it does by default: they let the users of the package check where and how it was built. remove the input",
            quote(&uses.value)
        ),
    );
}

/// `commandLabel`: the start of a command as written, for messages: the name and up to two more words that are not
/// expansions (`python -m build`, `npm run build`).
fn command_label(c: &Command) -> String {
    let Some(i) = c.words.iter().position(|w| c.is_name_word(w)) else { return c.name.clone() };
    let mut parts = Vec::new();
    for w in &c.words[i..] {
        if parts.len() == 3 || w.dynamic() {
            break;
        }
        parts.push(w.value.as_str());
    }
    parts.join(" ")
}

/// `isBuildCommand`: the command builds the project or installs its dependencies, which runs the code of the
/// project and of its dependencies.
fn is_build_command(c: &Command) -> bool {
    if let Some(inst) = c.installs() {
        if inst.run || inst.global {
            return false;
        }
        if !matches!(inst.ecosystem, "pypi" | "npm" | "crates" | "go" | "rubygems") {
            return false;
        }
        if !inst.packages.is_empty() && inst.requirements.is_empty() {
            let only_tools = inst.packages.iter().all(|p| {
                !p.dynamic && PUBLISHER_TOOLS.contains(&jactionlint_core::gofmt::go_to_lower(&p.name).as_str())
            });
            if only_tools {
                return false;
            }
        }
        return true;
    }
    // the spelling on Windows: `MSBuild.exe`, `NuGet.exe`, `npm.cmd`; the case does not matter there
    let mut name = jactionlint_core::gofmt::go_to_lower(c.name.strip_prefix("./").unwrap_or(&c.name));
    for suffix in [".exe", ".cmd", ".bat"] {
        if let Some(n) = name.strip_suffix(suffix) {
            name = n.to_string();
        }
    }
    // the tools that the analyzer knows are normalized by it, so they take the same path as the plain spelling
    let sub = jactionlint_core::gofmt::go_to_lower(c.sub(0));
    let sub = sub.as_str();
    let name = name.as_str();
    if matches!(
        name,
        "make"
            | "gmake"
            | "cmake"
            | "ninja"
            | "rake"
            | "tox"
            | "nox"
            | "gradle"
            | "gradlew"
            | "mvn"
            | "mvnw"
            | "msbuild"
            | "pyproject-build"
    ) {
        return true;
    }
    if name == "build" && c.name_word.is_some() {
        return true;
    }
    if name.starts_with("python") {
        for (i, a) in c.args.iter().enumerate() {
            if a.value == "-m"
                && i + 1 < c.args.len()
                && (c.args[i + 1].value == "build" || c.args[i + 1].value == "setuptools")
                || a.value.ends_with("setup.py")
            {
                return true;
            }
        }
        return false;
    }
    if c.tool == "uv" {
        return sub == "build" || sub == "sync";
    }
    if matches!(name, "poetry" | "hatch" | "flit" | "pdm") {
        return sub == "build" || sub == "install";
    }
    if c.tool == "cargo" {
        return matches!(sub, "build" | "test" | "check" | "package");
    }
    if c.tool == "go" {
        return matches!(sub, "build" | "test" | "generate");
    }
    if name == "nuget" || name == "nuget.exe" {
        return sub == "restore";
    }
    if name == "dotnet" {
        return matches!(sub, "build" | "pack" | "restore" | "test");
    }
    if matches!(c.tool.as_str(), "npm" | "pnpm" | "yarn" | "bun") {
        return matches!(sub, "run" | "run-script" | "test" | "build" | "pack" | "rebuild" | "prepare" | "compile");
    }
    if c.tool == "gem" {
        return sub == "build";
    }
    if name == "bundle" {
        return sub == "install" || sub == "exec";
    }
    false
}
