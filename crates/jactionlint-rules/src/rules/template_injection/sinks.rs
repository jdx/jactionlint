//! The places other than run: scripts where text becomes code or a command line, and the attacker controlled
//! expressions in them (injection_sinks.go). The rule template-injection reports the findings. Three kinds of places
//! are covered:
//!
//! - fields that GitHub itself passes to docker: container and service options, image, entrypoint, command and
//!   volumes, and the args and entrypoint of a Docker step (shell: takes no expression);
//! - inputs of well-known actions that run their value as code ([`CODE_EXEC_TABLE`]);
//! - inputs of AI agent actions (`agent_actions`), where the value is a prompt or the arguments and settings of the
//!   agent.

use jactionlint_core::gofmt::{go_quote, go_to_lower};
use jactionlint_workflow::ast::{Container, Exec, Job, Step, Str, go_space};

use super::agent_actions::agent_of;
use super::context::{CtxRef, TiContext, TiTier, UntrustedMatch, is_known_context, match_untrusted};
use crate::support::exprs::ExprSpan;

/// `codeExecEntry`: a well-known action with inputs whose value is run as code, like the run: of a step.
pub struct CodeExecEntry {
    /// The lower case owner/repo[/path] of the action.
    pub action: &'static str,
    /// The lower case names of the inputs.
    pub inputs: &'static [&'static str],
    /// Where the behavior can be checked: the action.yml of the action, or its source when the action.yml does not
    /// say what the input does.
    pub source: &'static str,
}

const fn entry(action: &'static str, inputs: &'static [&'static str], source: &'static str) -> CodeExecEntry {
    CodeExecEntry { action, inputs, source }
}

/// `codeExecTable`: the inputs of well-known actions whose value is run as code. An expression in them is expanded
/// into the source code just as in a run: script. Add an entry only after reading the code of the action: an input
/// that is a plain argument of a program is not code.
pub const CODE_EXEC_TABLE: &[CodeExecEntry] = &[
    entry("actions/github-script", &["script"], "https://github.com/actions/github-script/blob/HEAD/action.yml"),
    entry("amadevus/pwsh-script", &["script"], "https://github.com/Amadevus/pwsh-script/blob/HEAD/action.yml"),
    entry("appleboy/ssh-action", &["script"], "https://github.com/appleboy/ssh-action/blob/HEAD/action.yml"),
    entry(
        "addnab/docker-run-action",
        &["options", "run"],
        "https://github.com/addnab/docker-run-action/blob/HEAD/action.yml",
    ),
    entry("azure/cli", &["inlinescript"], "https://github.com/Azure/cli/blob/HEAD/action.yml"),
    entry("azure/powershell", &["inlinescript"], "https://github.com/Azure/powershell/blob/HEAD/action.yml"),
    entry("borales/actions-yarn", &["cmd"], "https://github.com/Borales/actions-yarn/blob/HEAD/action.yml"),
    entry(
        "cardinalby/js-eval-action",
        &["expression"],
        "https://github.com/cardinalby/js-eval-action/blob/HEAD/action.yml",
    ),
    entry(
        "cloudflare/wrangler-action",
        &["precommands", "postcommands"],
        "https://github.com/cloudflare/wrangler-action/blob/HEAD/src/wranglerAction.ts (execCommands runs each line with child_process.exec)",
    ),
    entry(
        "cross-the-world/ssh-pipeline",
        &["script"],
        "https://github.com/cross-the-world/ssh-pipeline/blob/HEAD/action.yml",
    ),
    entry(
        "cypress-io/github-action",
        &["build", "command", "command-prefix", "install-command", "start", "start-windows"],
        "https://github.com/cypress-io/github-action/blob/HEAD/action.yml",
    ),
    entry(
        "d3rhase/ssh-command-action",
        &["command"],
        "https://github.com/D3rHase/ssh-command-action/blob/HEAD/action.yml",
    ),
    entry("devcontainers/ci", &["runcmd"], "https://github.com/devcontainers/ci/blob/HEAD/action.yml"),
    entry("fifsky/ssh-action", &["command"], "https://github.com/fifsky/ssh-action/blob/HEAD/action.yml"),
    entry("gabrielbb/xvfb-action", &["run"], "https://github.com/GabrielBB/xvfb-action/blob/HEAD/action.yml"),
    entry(
        "garygrossgarten/github-action-ssh",
        &["command"],
        "https://github.com/garygrossgarten/github-action-ssh/blob/HEAD/action.yml",
    ),
    entry(
        "google-github-actions/ssh-compute",
        &["command"],
        "https://github.com/google-github-actions/ssh-compute/blob/HEAD/action.yml",
    ),
    entry(
        "jannekem/run-python-action",
        &["code"],
        "https://github.com/jannekem/run-python-action/blob/HEAD/action.yml",
    ),
    entry("jimcronqvist/action-ssh", &["command"], "https://github.com/JimCronqvist/action-ssh/blob/HEAD/action.yml"),
    entry("mathiasvr/command-output", &["run"], "https://github.com/mathiasvr/command-output/blob/HEAD/action.yml"),
    entry("matootie/dokku", &["command"], "https://github.com/matootie/dokku/blob/HEAD/action.yml"),
    entry(
        "mikefarah/yq",
        &["cmd"],
        "https://github.com/mikefarah/yq/blob/HEAD/github-action/entrypoint.sh (eval \"$1\")",
    ),
    entry(
        "nick-fields/retry",
        &["command", "on_retry_command"],
        "https://github.com/nick-fields/retry/blob/HEAD/action.yml",
    ),
    entry(
        "nick-invision/retry",
        &["command", "on_retry_command"],
        "https://github.com/nick-invision/retry/blob/HEAD/action.yml (the former name of nick-fields/retry)",
    ),
    entry(
        "wandalen/wretry.action",
        &["command", "pre_retry_command"],
        "https://github.com/Wandalen/wretry.action/blob/HEAD/action.yml",
    ),
];

/// `isCodeExecInput`: the input of the action given by the uses: value is run as code. The input name must be lower
/// case.
pub fn is_code_exec_input(uses: &str, input: &str) -> bool {
    let lower = go_to_lower(uses.trim_matches(go_space));
    let name = lower.split_once('@').map_or(lower.as_str(), |(n, _)| n);
    CODE_EXEC_TABLE.iter().any(|e| e.action == name && e.inputs.contains(&input))
}

/// `tiCode`: a string of a step which is run as code.
pub struct TiCode<'a> {
    pub s: &'a Str,
    /// The step when the string is its run: script. `None` for inputs of actions.
    pub run: Option<&'a jactionlint_workflow::ast::ExecRun>,
}

/// `codeStringsOf`: the strings of the step which are run as code, in a deterministic order.
pub fn code_strings_of(step: &Step) -> Vec<TiCode<'_>> {
    match &step.exec {
        Some(Exec::Run(e)) => match &e.run {
            Some(r) => vec![TiCode { s: r, run: Some(e) }],
            None => Vec::new(),
        },
        Some(Exec::Action(e)) => {
            let Some(uses) = &e.uses else { return Vec::new() };
            let mut names: Vec<&String> =
                e.inputs.iter().flatten().filter(|(n, _)| is_code_exec_input(&uses.value, n)).map(|(n, _)| n).collect();
            names.sort();
            let inputs = e.inputs.as_ref();
            names.into_iter().filter_map(|n| inputs?.get(n)).map(|i| TiCode { s: &i.value, run: None }).collect()
        }
        _ => Vec::new(),
    }
}

/// `injectionSink`: a string that is read as a command line, as code or as the instructions of an agent.
pub struct InjectionSink<'a> {
    pub s: &'a Str,
    /// Names the field with its owner, e.g. "the options of the container of the job".
    pub what: String,
    /// Says how the value is interpreted and what an attacker gains.
    pub why: &'static str,
    /// Says what to do instead.
    pub fix: &'static str,
}

pub const FIXED_VALUE_FIX: &str =
    "use a fixed value, or choose one from a fixed list such as a matrix or an input of type choice";

fn container_sinks<'a>(c: Option<&'a Container>, owner: &str) -> Vec<InjectionSink<'a>> {
    let Some(c) = c else { return Vec::new() };
    let mut ret = Vec::new();
    let mut add = |s: Option<&'a Str>, what: &str, why: &'static str| {
        if let Some(s) = s
            && s.contains_expression()
        {
            ret.push(InjectionSink { s, what: format!("{what} of {owner}"), why, fix: FIXED_VALUE_FIX });
        }
    };
    add(
        c.options.as_ref(),
        "the options",
        "docker reads them as command line flags, so text from an attacker can add flags such as --privileged, --volume or --entrypoint",
    );
    add(c.image.as_ref(), "the image", "the job would run an image that an attacker names");
    add(c.entrypoint.as_ref(), "the entrypoint", "it is the program that the container runs");
    add(c.command.as_ref(), "the command", "it is the command line that the container runs");
    for v in c.volumes.iter().flatten() {
        add(Some(v), "a volume", "an attacker could mount any path of the runner into the container");
    }
    ret
}

/// `jobSinks`: the strings of the job that are read as command lines by docker or by a shell.
pub fn job_sinks(j: &Job) -> Vec<InjectionSink<'_>> {
    let mut ret = container_sinks(j.container.as_ref(), "the container of the job");
    if let Some(services) = j.services.as_ref().and_then(|s| s.value.as_ref()) {
        let mut ids: Vec<&String> = services.keys().collect();
        ids.sort();
        for id in ids {
            let s = &services[id];
            ret.extend(container_sinks(Some(&s.container), &format!("the service {}", go_quote(id))));
        }
    }
    ret
}

/// `stepSinks`: the strings of the step, other than the code that [`code_strings_of`] returns, which docker reads as a
/// command line, and the inputs of AI agent actions.
pub fn step_sinks(s: &Step) -> Vec<InjectionSink<'_>> {
    let mut ret = Vec::new();
    if let Some(Exec::Action(e)) = &s.exec {
        let Some(uses) = &e.uses else { return Vec::new() };
        if go_to_lower(&uses.value).starts_with("docker://") {
            if let Some(a) = &e.args
                && a.contains_expression()
            {
                ret.push(InjectionSink {
                    s: a,
                    what: "the args of the Docker step".into(),
                    why: "they are the command line that the container runs",
                    fix: FIXED_VALUE_FIX,
                });
            }
            if let Some(a) = &e.entrypoint
                && a.contains_expression()
            {
                ret.push(InjectionSink {
                    s: a,
                    what: "the entrypoint of the Docker step".into(),
                    why: "it is the program that the container runs",
                    fix: FIXED_VALUE_FIX,
                });
            }
        }
        if let Some(agent) = agent_of(e) {
            ret.extend(agent.sinks(e));
        }
    }
    ret
}

/// `sinkHit`: an attacker controlled expression in a sink.
pub struct SinkHit<'n> {
    /// [`TiTier::Direct`], [`TiTier::Subtree`] or [`TiTier::Env`].
    pub tier: TiTier,
    pub r: CtxRef<'n>,
    pub source: String,
}

impl TiContext<'_> {
    /// `sinkHitOf`: whether the expression is attacker controlled. Unlike a script, a sink is not reported for an
    /// expression whose value is merely free text: a matrix value or an input in the options of a container is
    /// normal, and only a value from the attacker is the problem.
    pub fn sink_hit_of<'n>(&self, sp: &'n ExprSpan) -> Option<SinkHit<'n>> {
        let refs = super::context::expr_context_refs(&sp.node);
        for r in &refs {
            if !is_known_context(&r.path[0]) {
                continue;
            }
            match match_untrusted(&r.path) {
                (UntrustedMatch::Leaf, leaf) => {
                    return Some(SinkHit { tier: TiTier::Direct, r: r.clone(), source: leaf });
                }
                (UntrustedMatch::Subtree, leaf) => {
                    return Some(SinkHit { tier: TiTier::Subtree, r: r.clone(), source: leaf });
                }
                _ => {}
            }
            // Free text of an outsider which the table does not list (the previous title of an issue, the title of a
            // wiki page)
            if self.outsider_text && self.outsider_event_text(&r.path).is_some() {
                return Some(SinkHit { tier: TiTier::Direct, r: r.clone(), source: r.string() });
            }
        }
        self.step?; // the env context is not available where there is no step
        for r in &refs {
            if r.path[0] == "env" && r.path.len() == 2 {
                if let Some(t) = self.env_taint(&r.path[1], 0) {
                    return Some(SinkHit { tier: TiTier::Env, r: r.clone(), source: t });
                }
                if self.outsider_text
                    && let Some(t) = self.env_outsider_text(&r.path[1], 0)
                {
                    return Some(SinkHit { tier: TiTier::Env, r: r.clone(), source: t });
                }
            }
        }
        None
    }
}

impl SinkHit<'_> {
    /// `message`: the finding for the sink.
    pub fn message(&self, src: &str, s: &InjectionSink<'_>) -> String {
        let name = go_quote(&self.r.display(src));
        match self.tier {
            TiTier::Subtree => format!(
                "{name} includes potentially untrusted properties such as {} and is expanded into {}. {}. {}",
                go_quote(&self.source),
                s.what,
                s.why,
                s.fix
            ),
            TiTier::Env => format!(
                "environment variable {name} holds the potentially untrusted input {} and is expanded into {}. {}. {}",
                go_quote(&self.source),
                s.what,
                s.why,
                s.fix
            ),
            _ => format!("{name} is potentially untrusted and is expanded into {}. {}. {}", s.what, s.why, s.fix),
        }
    }
}
