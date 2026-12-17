//! The knowledge about AI agent actions (agent_actions.go): which inputs are the prompt or the arguments of the agent
//! (template-injection reports attacker controlled expressions in them), which inputs open the action to users
//! without write access, and which settings turn off the safeguards of the agent (agentic-actions reports them).
//! Everything is read from the action.yml and the documentation of the action, and `source` says where. The list
//! changes often: an action that is not here is not checked.

use jactionlint_core::gofmt::{go_equal_fold, go_quote, go_to_lower};
use jactionlint_workflow::ast::{ExecAction, Pos, Str, go_space};
use jactionlint_workflow::uses::{UsesKind, UsesRef};

use super::sinks::{FIXED_VALUE_FIX, InjectionSink};
use crate::support::exprs::scan_exprs;

/// `agentOpenGate`: an input that lets users without write access start the agent.
#[derive(Debug)]
pub struct AgentOpenGate {
    pub input: &'static str,
    /// The value that opens the gate to everybody.
    pub wildcard: &'static str,
    /// Describes whom the value lets in.
    pub who: &'static str,
    /// The input only lets bots in: people without write access are still checked.
    pub bots: bool,
}

/// `agentIssue`: a problem with a setting of the agent, at the position of the input.
#[derive(Debug, Clone, PartialEq)]
pub struct AgentIssue {
    pub pos: Pos,
    pub msg: String,
}

type UnsafeFn = fn(&ExecAction, bool) -> Vec<AgentIssue>;
type RestrictedFn = fn(&ExecAction) -> bool;

/// `agentAction`: an AI agent action.
pub struct AgentAction {
    /// The lower case owner/repo[/path] of the action.
    pub name: &'static str,
    /// How messages call the action.
    pub title: &'static str,
    /// The lower case names of the inputs with the instructions of the agent.
    pub prompts: &'static [&'static str],
    /// The lower case names of the inputs that are the command line arguments or the settings of the agent: an
    /// attacker who controls them can add tools, servers or hooks.
    pub config: &'static [&'static str],
    /// The lower case names of the inputs that hold environment variables for the agent.
    pub env_inputs: &'static [&'static str],
    /// The action checks that the user who started it has write access, before it runs the agent. An action without
    /// the check runs for whoever can trigger the workflow.
    pub gated: bool,
    /// The inputs that switch the check of a gated action off.
    pub open_gate: &'static [AgentOpenGate],
    /// Finds the settings that turn the safeguards of the agent off. The boolean is whether the job runs on Windows.
    pub unsafe_: Option<UnsafeFn>,
    /// Whether the step limits the agent to a short list of tools or to a read-only sandbox, so that an agent that
    /// was steered can do little.
    pub restricted: Option<RestrictedFn>,
    /// Where the inputs and the behavior are documented.
    pub source: &'static str,
}

const CLAUDE_OPEN_GATE: &[AgentOpenGate] = &[
    AgentOpenGate {
        input: "allowed_non_write_users",
        wildcard: "*",
        who: "everybody, including users without write access,",
        bots: false,
    },
    AgentOpenGate {
        input: "allowed_bots",
        wildcard: "*",
        who: "every bot and GitHub App, whether or not it has write access,",
        bots: true,
    },
];

const NONE: AgentAction = AgentAction {
    name: "",
    title: "",
    prompts: &[],
    config: &[],
    env_inputs: &[],
    gated: false,
    open_gate: &[],
    unsafe_: None,
    restricted: None,
    source: "",
};

/// `agentActions`.
pub static AGENT_ACTIONS: &[AgentAction] = &[
    AgentAction {
        name: "anthropics/claude-code-action",
        title: "Claude Code Action",
        // direct_prompt, override_prompt, custom_instructions and mcp_config are inputs of the v0 releases.
        prompts: &["prompt", "direct_prompt", "override_prompt", "custom_instructions"],
        config: &["claude_args", "settings", "allowed_tools", "disallowed_tools", "mcp_config", "claude_env"],
        env_inputs: &["claude_env"],
        gated: true,
        open_gate: CLAUDE_OPEN_GATE,
        unsafe_: Some(unsafe_claude),
        restricted: Some(restricted_claude),
        source: "https://github.com/anthropics/claude-code-action/blob/main/action.yml and docs/security.md",
    },
    AgentAction {
        name: "anthropics/claude-code-base-action",
        title: "Claude Code Base Action",
        prompts: &["prompt", "direct_prompt", "custom_instructions"],
        config: &["claude_args", "settings", "allowed_tools", "disallowed_tools", "mcp_config", "claude_env"],
        env_inputs: &["claude_env"],
        unsafe_: Some(unsafe_claude),
        restricted: Some(restricted_claude),
        source: "https://github.com/anthropics/claude-code-base-action/blob/main/action.yml",
        ..NONE
    },
    AgentAction {
        name: "anthropics/claude-code-security-review",
        title: "Claude Code Security Reviewer",
        source: "https://github.com/anthropics/claude-code-security-review/blob/main/action.yml",
        ..NONE
    },
    AgentAction {
        name: "google-github-actions/run-gemini-cli",
        title: "run-gemini-cli",
        prompts: &["prompt"],
        config: &["settings", "extensions"],
        unsafe_: Some(|e, w| unsafe_gemini("settings", e, w)),
        restricted: Some(|e| restricted_gemini("settings", e)),
        source: "https://github.com/google-github-actions/run-gemini-cli/blob/main/action.yml",
        ..NONE
    },
    AgentAction {
        name: "google-gemini/gemini-cli-action",
        title: "Gemini CLI Action",
        prompts: &["prompt"],
        config: &["settings_json"],
        unsafe_: Some(|e, w| unsafe_gemini("settings_json", e, w)),
        restricted: Some(|e| restricted_gemini("settings_json", e)),
        source: "https://github.com/google-gemini/gemini-cli-action/blob/main/action.yml",
        ..NONE
    },
    AgentAction {
        name: "openai/codex-action",
        title: "Codex Action",
        prompts: &["prompt"],
        config: &["codex-args"],
        gated: true,
        open_gate: &[AgentOpenGate {
            input: "allow-users",
            wildcard: "*",
            who: "everybody, including users without write access,",
            bots: false,
        }],
        unsafe_: Some(unsafe_codex),
        restricted: Some(restricted_codex),
        source: "https://github.com/openai/codex-action/blob/main/action.yml and README.md",
        ..NONE
    },
    AgentAction {
        name: "actions/ai-inference",
        title: "AI inference",
        prompts: &["prompt", "system-prompt"],
        config: &["copilot-allow-tools"],
        unsafe_: Some(unsafe_ai_inference),
        source: "https://github.com/actions/ai-inference/blob/main/action.yml",
        ..NONE
    },
    AgentAction {
        name: "factory-ai/droid-action",
        title: "Droid",
        config: &["droid_args", "settings"],
        gated: true,
        open_gate: CLAUDE_OPEN_GATE,
        unsafe_: Some(unsafe_droid),
        source: "https://github.com/Factory-AI/droid-action/blob/main/action.yml",
        ..NONE
    },
    AgentAction {
        name: "sst/opencode/github",
        title: "opencode",
        prompts: &["prompt"],
        gated: true,
        source: "https://github.com/sst/opencode/blob/master/github/action.yml",
        ..NONE
    },
    AgentAction {
        name: "anomalyco/opencode/github",
        title: "opencode",
        prompts: &["prompt"],
        gated: true,
        source: "https://github.com/anomalyco/opencode/blob/master/github/action.yml",
        ..NONE
    },
    AgentAction {
        name: "openhands/openhands-github-action",
        title: "OpenHands",
        prompts: &["prompt"],
        source: "https://github.com/OpenHands/openhands-github-action/blob/main/action.yml",
        ..NONE
    },
    AgentAction {
        name: "warpdotdev/oz-agent-action",
        title: "Oz agent",
        prompts: &["prompt"],
        config: &["mcp"],
        source: "https://github.com/warpdotdev/oz-agent-action/blob/main/action.yml",
        ..NONE
    },
    AgentAction {
        name: "qodo-ai/pr-agent",
        title: "PR-Agent",
        prompts: &["artifact_instructions"],
        source: "https://github.com/qodo-ai/pr-agent/blob/main/action.yaml",
        ..NONE
    },
    AgentAction {
        name: "codium-ai/pr-agent",
        title: "PR-Agent",
        prompts: &["artifact_instructions"],
        source: "https://github.com/qodo-ai/pr-agent/blob/main/action.yaml (the former name of qodo-ai/pr-agent)",
        ..NONE
    },
];

/// `agentOf`: the AI agent action which the step runs.
pub fn agent_of(e: &ExecAction) -> Option<&'static AgentAction> {
    let uses = e.uses.as_ref()?;
    if uses.value.is_empty() || uses.contains_expression() {
        return None;
    }
    let u = UsesRef::parse(&uses.value);
    if u.kind != UsesKind::Action {
        return None;
    }
    let name = u.canonical_name();
    AGENT_ACTIONS.iter().find(|a| a.name == name)
}

/// The input of the step by its lower case name (`e.Inputs[name]`).
fn input<'e>(e: &'e ExecAction, name: &str) -> Option<&'e Str> {
    e.inputs.as_ref()?.get(name).map(|i| &i.value)
}

impl AgentAction {
    /// `sinks`: the inputs of the step in which an expression from an attacker is dangerous.
    pub fn sinks<'e>(&self, e: &'e ExecAction) -> Vec<InjectionSink<'e>> {
        let mut ret = Vec::new();
        let mut add = |names: &[&str], why: &'static str, fix: &'static str| {
            for n in names {
                let Some(v) = input(e, n) else { continue };
                if !v.contains_expression() {
                    continue;
                }
                ret.push(InjectionSink {
                    s: v,
                    what: format!("the {} input of {}", go_quote(n), self.title),
                    why,
                    fix,
                });
            }
        };
        add(
            self.prompts,
            "the agent reads the prompt as instructions, so text from an attacker can steer the agent, and quoting or escaping cannot prevent that",
            "do not put event data in the prompt: let the agent read it with its own tools, and give the agent only the permissions, secrets and tools that the worst instruction could use",
        );
        add(
            self.config,
            "the action hands it to the agent as command line arguments or settings, so text from an attacker can add tools, servers or hooks",
            FIXED_VALUE_FIX,
        );
        ret
    }
}

// --- settings that turn the safeguards of an agent off ---------------------------------------------------------

/// `shellWords`: splits a command line like a POSIX shell does, without expanding anything.
pub fn shell_words(s: &str) -> Vec<String> {
    let b = s.as_bytes();
    let mut words = Vec::new();
    let mut cur: Vec<u8> = Vec::new();
    let mut in_word = false;
    let mut quote = 0u8;
    let mut i = 0;
    while i < b.len() {
        let c = b[i];
        if quote == b'\'' {
            if c == b'\'' {
                quote = 0;
            } else {
                cur.push(c);
            }
        } else if quote == b'"' {
            if c == b'"' {
                quote = 0;
            } else if c == b'\\' && i + 1 < b.len() && b"\"\\$`".contains(&b[i + 1]) {
                i += 1;
                cur.push(b[i]);
            } else {
                cur.push(c);
            }
        } else if c == b'\'' || c == b'"' {
            quote = c;
            in_word = true;
        } else if c == b'\\' && i + 1 < b.len() {
            i += 1;
            cur.push(b[i]);
            in_word = true;
        } else if matches!(c, b' ' | b'\t' | b'\n' | b'\r') {
            if in_word {
                words.push(String::from_utf8_lossy(&cur).into_owned());
                cur.clear();
                in_word = false;
            }
        } else {
            cur.push(c);
            in_word = true;
        }
        i += 1;
    }
    if in_word {
        words.push(String::from_utf8_lossy(&cur).into_owned());
    }
    words
}

/// `splitToolList`: splits a list of tool rules such as `Bash(git:*),Edit Read` at commas and white space that are
/// not inside parentheses.
pub fn split_tool_list(s: &str) -> Vec<String> {
    let b = s.as_bytes();
    let mut ret = Vec::new();
    let (mut depth, mut start) = (0usize, 0usize);
    let mut flush = |start: usize, end: usize| {
        let t = s[start..end].trim_matches(go_space);
        if !t.is_empty() {
            ret.push(t.to_string());
        }
    };
    for (i, &c) in b.iter().enumerate() {
        match c {
            b'(' => depth += 1,
            b')' => depth = depth.saturating_sub(1),
            b',' | b' ' | b'\t' | b'\n' | b'\r' if depth == 0 => {
                flush(start, i);
                start = i + 1;
            }
            _ => {}
        }
    }
    flush(start, b.len());
    ret
}

/// `anyCodeCommands`: the programs that run whatever they are given. An allow rule for one of them with a wildcard
/// allows any code.
const ANY_CODE_COMMANDS: &[&str] = &[
    "bash",
    "sh",
    "zsh",
    "dash",
    "ksh",
    "fish",
    "eval",
    "exec",
    "env",
    "xargs",
    "sudo",
    "python",
    "python3",
    "node",
    "nodejs",
    "deno",
    "bun",
    "perl",
    "ruby",
    "php",
    "npx",
    "bunx",
    "pnpx",
    "aubx",
    "uvx",
    "pipx",
    "docker",
    "pwsh",
    "powershell",
];

/// `networkCommands`: send data to a host of the caller's choice.
const NETWORK_COMMANDS: &[&str] = &["curl", "wget", "nc", "ncat", "netcat", "ssh", "scp"];

fn go_fields(s: &str) -> Vec<&str> {
    s.split(go_space).filter(|w| !w.is_empty()).collect()
}

/// `riskyToolRule`: why an allow rule of an agent, like `Bash(python:*)`, gives the agent more than a workflow should.
/// `shell` is the name of the shell tool and `web` the name of the tool that fetches URLs; `web` can be empty. `None`
/// for a rule that is fine.
pub fn risky_tool_rule(rule: &str, shell: &str, web: &str) -> Option<String> {
    let rule = rule.trim_matches(go_space);
    let (mut name, mut spec, mut has_spec) = (rule, "", false);
    if let Some(i) = rule.find('(')
        && rule.ends_with(')')
    {
        name = rule[..i].trim_matches(go_space);
        spec = &rule[i + 1..rule.len() - 1];
        has_spec = true;
    }
    let spec = spec.trim_matches(go_space);
    let q = go_quote(rule);
    if go_equal_fold(name, shell) {
        let wild = spec.trim_matches(|c| matches!(c, '*' | ':' | ' ' | '\t'));
        let had_wild = spec.contains('*');
        if !has_spec || spec.is_empty() || (had_wild && wild.is_empty()) {
            return Some(format!("{q} lets the agent run any shell command"));
        }
        if had_wild && only_flags_after_command(wild) {
            let cmd = go_to_lower(go_fields(wild)[0]);
            if ANY_CODE_COMMANDS.contains(&cmd.as_str()) {
                return Some(format!("{q} lets the agent run any code through {cmd}"));
            }
            if NETWORK_COMMANDS.contains(&cmd.as_str()) {
                return Some(format!("{q} lets the agent send data to any host with {cmd}"));
            }
        }
    } else if !web.is_empty()
        && go_equal_fold(name, web)
        && (!has_spec || spec.is_empty() || spec == "*" || spec == "domain:*")
    {
        return Some(format!("{q} lets the agent request any URL, which is a way to send data out"));
    }
    None
}

/// `onlyFlagsAfterCommand`: the text is a command, or a command and nothing but flags: the wildcard of
/// `Bash(python -c:*)` still lets the agent give the program any code, which a path or a subcommand
/// (`Bash(git log:*)`) would not.
fn only_flags_after_command(text: &str) -> bool {
    let f = go_fields(text);
    !f.is_empty() && f[1..].iter().all(|w| w.starts_with('-'))
}

/// `exprMarker`: stands for a `${{ }}` expression in the text that [`claude_allow_rules`] reads.
const EXPR_MARKER: &str = "@@expression@@";

/// The value of the input with every `${{ }}` replaced by the text.
fn replace_exprs(v: &Str, with: &str) -> String {
    let mut s = v.value.clone();
    if v.contains_expression() {
        for sp in scan_exprs(v).iter().rev() {
            s.replace_range(sp.start..sp.end, with);
        }
    }
    s
}

/// `exprInput`: the value of the input with every `${{ }}` replaced by [`EXPR_MARKER`].
fn expr_input(e: &ExecAction, name: &str) -> Option<String> {
    input(e, name).map(|v| replace_exprs(v, EXPR_MARKER))
}

/// `literalInput`: the value of the input with every `${{ }}` replaced by 0, so that settings which only use an
/// expression for a detail (the telemetry flag of the Gemini CLI, say) can still be read. An expression is never
/// taken for a risky value.
fn literal_input(e: &ExecAction, name: &str) -> Option<Str> {
    let v = input(e, name)?;
    let mut c = v.clone();
    c.value = replace_exprs(v, "0");
    Some(c)
}

const ALLOWED_TOOLS_FLAGS: &[&str] = &["--allowedTools", "--allowed-tools", "--allowed_tools"];

/// The rules of the `--allowedTools` flag at the word `i`: its value and the words after it which are no flags.
fn allowed_tools_rules(words: &[String], i: usize, val: Option<&str>) -> Vec<String> {
    let mut rules = Vec::new();
    if let Some(v) = val {
        rules.extend(split_tool_list(v));
    }
    for w in words[i + 1..].iter().take_while(|w| !w.starts_with('-')) {
        rules.extend(split_tool_list(w));
    }
    rules
}

/// `claudeArgsIssues`: reads the arguments given to the Claude Code CLI.
fn claude_args_issues(s: &Str) -> Vec<AgentIssue> {
    let mut ret = Vec::new();
    let issue = |msg: String| AgentIssue { pos: s.pos, msg };
    let words = shell_words(&s.value);
    for (i, w) in words.iter().enumerate() {
        let (flag, val) = match w.split_once('=') {
            Some((f, v)) => (f, Some(v)),
            None => (w.as_str(), None),
        };
        let val_or_next = || val.map(str::to_string).or_else(|| words.get(i + 1).cloned()).unwrap_or_default();
        match flag {
            "--dangerously-skip-permissions" => ret.push(issue(
                "\"--dangerously-skip-permissions\" turns off every permission check of Claude Code".into(),
            )),
            "--permission-mode" => {
                if go_equal_fold(&val_or_next(), "bypassPermissions") {
                    ret.push(issue(
                        "\"--permission-mode bypassPermissions\" turns off every permission check of Claude Code"
                            .into(),
                    ));
                }
            }
            f if ALLOWED_TOOLS_FLAGS.contains(&f) => {
                for r in allowed_tools_rules(&words, i, val) {
                    if let Some(why) = risky_tool_rule(&r, "Bash", "WebFetch") {
                        ret.push(issue(format!("the allowed tools of Claude Code: {why}")));
                    }
                }
            }
            "--settings" => {
                let v = val_or_next();
                if v.trim_matches(go_space).starts_with('{') {
                    ret.extend(claude_settings_issues(&v, s.pos));
                }
            }
            _ => {}
        }
    }
    ret
}

go_struct!(ClaudePermissions { allow: json::Strings = "allow", default_mode: String = "defaultMode" });
go_struct!(ClaudeSettings { permissions: ClaudePermissions = "permissions" });

fn claude_settings_issues(value: &str, pos: Pos) -> Vec<AgentIssue> {
    let Ok(doc) = unmarshal_loose_json::<ClaudeSettings>(value) else { return Vec::new() };
    let mut ret = Vec::new();
    if go_equal_fold(&doc.permissions.default_mode, "bypassPermissions") {
        ret.push(AgentIssue {
            pos,
            msg: "\"permissions.defaultMode: bypassPermissions\" turns off every permission check of Claude Code"
                .into(),
        });
    }
    for r in doc.permissions.allow.get() {
        if let Some(why) = risky_tool_rule(r, "Bash", "WebFetch") {
            ret.push(AgentIssue { pos, msg: format!("the allowed tools of Claude Code: {why}") });
        }
    }
    ret
}

/// `claudeAllowRules`: the tool rules that the step allows in claude_args, in the settings and in the allowed_tools
/// input of the v0 releases.
fn claude_allow_rules(e: &ExecAction) -> Vec<String> {
    let mut rules = Vec::new();
    if let Some(s) = expr_input(e, "claude_args") {
        let words = shell_words(&s);
        for (i, w) in words.iter().enumerate() {
            let (flag, val) = match w.split_once('=') {
                Some((f, v)) => (f, Some(v)),
                None => (w.as_str(), None),
            };
            if ALLOWED_TOOLS_FLAGS.contains(&flag) {
                rules.extend(allowed_tools_rules(&words, i, val));
            }
        }
    }
    if let Some(s) = expr_input(e, "settings") {
        go_struct!(Permissions { allow: json::Strings = "allow" });
        go_struct!(Settings { permissions: Permissions = "permissions" });
        if let Ok(doc) = unmarshal_loose_json::<Settings>(&s) {
            rules.extend_from_slice(doc.permissions.allow.get());
        }
    }
    if let Some(s) = expr_input(e, "allowed_tools") {
        rules.extend(split_tool_list(&s));
    }
    rules
}

/// `restrictedClaude`: Claude Code in a workflow runs only the tools that are allowed, so a list of exact rules with
/// nothing risky in it limits a steered agent.
fn restricted_claude(e: &ExecAction) -> bool {
    let rules = claude_allow_rules(e);
    // a rule that comes from an expression can be anything
    !rules.is_empty()
        && rules.iter().all(|r| !r.contains(EXPR_MARKER) && risky_tool_rule(r, "Bash", "WebFetch").is_none())
}

fn unsafe_claude(e: &ExecAction, _windows: bool) -> Vec<AgentIssue> {
    let mut ret = Vec::new();
    if let Some(s) = literal_input(e, "claude_args") {
        ret.extend(claude_args_issues(&s));
    }
    if let Some(s) = literal_input(e, "settings") {
        ret.extend(claude_settings_issues(&s.value, s.pos));
    }
    // The allowed_tools input of the v0 releases is a comma separated list.
    if let Some(s) = literal_input(e, "allowed_tools") {
        for r in split_tool_list(&s.value) {
            if let Some(why) = risky_tool_rule(&r, "Bash", "WebFetch") {
                ret.push(AgentIssue { pos: s.pos, msg: format!("the allowed tools of Claude Code: {why}") });
            }
        }
    }
    ret
}

fn unsafe_gemini(settings: &str, e: &ExecAction, _windows: bool) -> Vec<AgentIssue> {
    let Some(s) = literal_input(e, settings) else { return Vec::new() };
    go_struct!(Tools { allowed: json::Strings = "allowed" });
    go_struct!(Settings { tools: Tools = "tools" });
    let Ok(doc) = unmarshal_loose_json::<Settings>(&s.value) else { return Vec::new() };
    let mut ret = Vec::new();
    for r in doc.tools.allowed.get() {
        if let Some(why) = risky_tool_rule(r, "run_shell_command", "web_fetch") {
            ret.push(AgentIssue {
                pos: s.pos,
                msg: format!("tools.allowed of the Gemini CLI settings skips the confirmation of a tool: {why}"),
            });
        }
    }
    ret
}

/// `restrictedGemini`: tools.core (coreTools in older settings) limits the built-in tools of the Gemini CLI to a list.
fn restricted_gemini(settings: &str, e: &ExecAction) -> bool {
    let Some(s) = literal_input(e, settings) else { return false };
    go_struct!(Tools { core: json::Strings = "core" });
    go_struct!(Settings { core_tools: json::Strings = "coreTools", tools: Tools = "tools" });
    let Ok(doc) = unmarshal_loose_json::<Settings>(&s.value) else { return false };
    let rules: Vec<&String> = doc.core_tools.get().iter().chain(doc.tools.core.get()).collect();
    !rules.is_empty() && rules.iter().all(|r| risky_tool_rule(r, "run_shell_command", "web_fetch").is_none())
}

/// `restrictedCodex`: the read-only sandbox lets Codex read but not change anything.
fn restricted_codex(e: &ExecAction) -> bool {
    ["sandbox", "safety-strategy", "permission-profile"]
        .iter()
        .any(|n| literal_input(e, n).is_some_and(|s| go_to_lower(&s.value).contains("read-only")))
}

fn unsafe_codex(e: &ExecAction, windows: bool) -> Vec<AgentIssue> {
    let mut ret = Vec::new();
    if let Some(s) = literal_input(e, "safety-strategy")
        && go_equal_fold(s.value.trim_matches(go_space), "unsafe")
        && !windows
    {
        ret.push(AgentIssue {
            pos: s.pos,
            msg: "\"safety-strategy: unsafe\" runs Codex with the privileges of the runner user, which can read the API key from memory and print it".into(),
        });
    }
    if let Some(s) = literal_input(e, "sandbox")
        && go_equal_fold(s.value.trim_matches(go_space), "danger-full-access")
    {
        ret.push(AgentIssue {
            pos: s.pos,
            msg: "\"sandbox: danger-full-access\" turns the sandbox of Codex off".into(),
        });
    }
    if let Some(s) = literal_input(e, "permission-profile")
        && go_to_lower(&s.value).contains("danger")
    {
        ret.push(AgentIssue {
            pos: s.pos,
            msg: format!(
                "the permission profile {} turns the sandbox of Codex off",
                go_quote(s.value.trim_matches(go_space))
            ),
        });
    }
    if let Some(s) = literal_input(e, "codex-args") {
        let lower = go_to_lower(&s.value);
        if lower.contains("--dangerously-bypass-approvals-and-sandbox")
            || lower.contains("--yolo")
            || lower.contains("danger-full-access")
        {
            ret.push(AgentIssue {
                pos: s.pos,
                msg: "the arguments of codex turn the sandbox and the approvals off".into(),
            });
        }
    }
    ret
}

fn unsafe_ai_inference(e: &ExecAction, _windows: bool) -> Vec<AgentIssue> {
    let Some(s) = literal_input(e, "copilot-allow-tools") else { return Vec::new() };
    split_tool_list(&s.value)
        .iter()
        .filter_map(|r| risky_tool_rule(r, "shell", ""))
        .map(|why| AgentIssue { pos: s.pos, msg: format!("copilot-allow-tools: {why}") })
        .collect()
}

fn unsafe_droid(e: &ExecAction, _windows: bool) -> Vec<AgentIssue> {
    let Some(s) = literal_input(e, "droid_args") else { return Vec::new() };
    if shell_words(&s.value).iter().any(|w| w == "--skip-permissions-unsafe") {
        return vec![AgentIssue {
            pos: s.pos,
            msg: "\"--skip-permissions-unsafe\" skips every permission prompt of Droid".into(),
        }];
    }
    Vec::new()
}

/// `agentActionNames`: the canonical names of the agent actions in a stable order, for documentation and tests.
pub fn agent_action_names() -> Vec<&'static str> {
    let mut names: Vec<&str> = AGENT_ACTIONS.iter().map(|a| a.name).collect();
    names.sort();
    names
}

/// `unmarshalLooseJSON`: decodes the settings of an agent into the struct `T` (see `go_struct!`). The settings files
/// of the agents tolerate comments and trailing commas (the example of the Gemini CLI action has a trailing comma),
/// which encoding/json rejects.
fn unmarshal_loose_json<T: json::Decode + Default>(s: &str) -> Result<T, ()> {
    json::unmarshal(&json::parse(&strip_loose_json(s.as_bytes()))?)
}

/// A Go struct that settings decode into: its fields, their types and their JSON names.
macro_rules! go_struct {
    ($name:ident { $($field:ident: $ty:ty = $key:literal),* $(,)? }) => {
        #[derive(Default)]
        struct $name {
            $($field: $ty),*
        }

        impl json::Decode for $name {
            fn decode(&mut self, v: &json::J, err: &mut bool) {
                json::decode_struct(v, err, &mut [$(($key, &mut self.$field as &mut dyn json::Decode)),*]);
            }
        }
    };
}
use go_struct;

/// `stripLooseJSON`: removes comments and trailing commas outside of strings.
pub fn strip_loose_json(input: &[u8]) -> Vec<u8> {
    let mut out: Vec<u8> = Vec::with_capacity(input.len());
    let mut in_str = false;
    let mut i = 0;
    while i < input.len() {
        let c = input[i];
        if in_str {
            out.push(c);
            if c == b'\\' && i + 1 < input.len() {
                i += 1;
                out.push(input[i]);
            } else if c == b'"' {
                in_str = false;
            }
        } else if c == b'"' {
            in_str = true;
            out.push(c);
        } else if c == b'/' && i + 1 < input.len() && input[i + 1] == b'/' {
            while i < input.len() && input[i] != b'\n' {
                i += 1;
            }
            out.push(b'\n');
        } else if c == b'/' && i + 1 < input.len() && input[i + 1] == b'*' {
            i += 2;
            while i + 1 < input.len() && !(input[i] == b'*' && input[i + 1] == b'/') {
                i += 1;
            }
            i += 1;
        } else if c == b'}' || c == b']' {
            // drop a comma before the closing bracket
            let mut j = out.len();
            while j > 0 && matches!(out[j - 1], b' ' | b'\t' | b'\n' | b'\r') {
                j -= 1;
            }
            if j > 0 && out[j - 1] == b',' {
                out.remove(j - 1);
            }
            out.push(c);
        } else {
            out.push(c);
        }
        i += 1;
    }
    out
}

/// A JSON value with the order of the members of its objects, and what `json.Unmarshal` does with it when it decodes
/// into a struct (`Decode`): every member is decoded in order into the field it matches, so a later duplicate decodes
/// again into what the earlier one left, and a value of the wrong type anywhere makes the whole decoding an error.
pub(crate) mod json {
    use jactionlint_core::gofmt::go_equal_fold;

    #[derive(Debug, Clone, PartialEq)]
    pub enum J {
        Null,
        Bool,
        Number,
        Str(String),
        Arr(Vec<J>),
        Obj(Vec<(String, J)>),
    }

    /// A Go value that `json.Unmarshal` decodes a JSON value into, in place.
    pub trait Decode {
        /// Decodes `v` into `self`. A value of the wrong type sets `err` and leaves `self` as it is: Go remembers
        /// the error, decodes the rest, and then returns the error.
        fn decode(&mut self, v: &J, err: &mut bool);
    }

    /// `json.Unmarshal(doc, &v)` into a new zero value; any value of the wrong type is an error.
    pub fn unmarshal<T: Decode + Default>(doc: &J) -> Result<T, ()> {
        let mut v = T::default();
        let mut err = false;
        v.decode(doc, &mut err);
        if err { Err(()) } else { Ok(v) }
    }

    /// A struct with the fields `fields`, by their JSON names. A null leaves it as it is; each member of an object
    /// decodes into the field of the same name, or else into one whose name equals it ignoring case, and members
    /// without a field are skipped.
    pub fn decode_struct(v: &J, err: &mut bool, fields: &mut [(&str, &mut dyn Decode)]) {
        match v {
            J::Null => {}
            J::Obj(m) => {
                for (k, val) in m {
                    let i = fields
                        .iter()
                        .position(|(n, _)| n == k)
                        .or_else(|| fields.iter().position(|(n, _)| go_equal_fold(n, k)));
                    if let Some(i) = i {
                        fields[i].1.decode(val, err);
                    }
                }
            }
            _ => *err = true,
        }
    }

    /// A `string`: a null leaves it as it is.
    impl Decode for String {
        fn decode(&mut self, v: &J, err: &mut bool) {
            match v {
                J::Null => {}
                J::Str(s) => s.clone_into(self),
                _ => *err = true,
            }
        }
    }

    /// A `[]string`. A null makes it nil and an empty array makes it empty. Any other array decodes element by
    /// element into the slice, and then the slice is cut to the length of the array, as Go does: an element of the
    /// backing array that is still there, also beyond the length after an earlier cut, is decoded into rather than
    /// replaced, so a null element keeps the string an earlier duplicate put there.
    #[derive(Debug, Default)]
    pub struct Strings {
        /// The elements of the backing array that were ever in the slice; elements beyond them are zero.
        backing: Vec<String>,
        len: usize,
    }

    impl Strings {
        pub fn get(&self) -> &[String] {
            &self.backing[..self.len]
        }
    }

    impl Decode for Strings {
        fn decode(&mut self, v: &J, err: &mut bool) {
            match v {
                J::Null => *self = Strings::default(),
                // a new slice: what the old backing array holds is gone
                J::Arr(a) if a.is_empty() => *self = Strings::default(),
                J::Arr(a) => {
                    // When Go grows the slice, its length is its capacity, so every element moves to the new array
                    // and the rest of it is zero.
                    for (i, e) in a.iter().enumerate() {
                        if i == self.backing.len() {
                            self.backing.push(String::new());
                        }
                        self.backing[i].decode(e, err);
                    }
                    self.len = a.len();
                }
                _ => *err = true,
            }
        }
    }

    /// Parses one JSON value, with white space around it.
    pub fn parse(b: &[u8]) -> Result<J, ()> {
        let mut p = Parser { b, i: 0, depth: 0 };
        p.ws();
        let v = p.value()?;
        p.ws();
        if p.i != b.len() {
            return Err(());
        }
        Ok(v)
    }

    /// The levels of arrays and objects that are kept; deeper ones are checked without recursion (`Parser::skip`).
    const KEEP: usize = 64;

    struct Parser<'b> {
        b: &'b [u8],
        i: usize,
        depth: usize,
    }

    impl Parser<'_> {
        fn ws(&mut self) {
            while self.i < self.b.len() && matches!(self.b[self.i], b' ' | b'\t' | b'\n' | b'\r') {
                self.i += 1;
            }
        }

        fn peek(&self) -> Option<u8> {
            self.b.get(self.i).copied()
        }

        fn lit(&mut self, s: &[u8], v: J) -> Result<J, ()> {
            if self.b[self.i..].starts_with(s) {
                self.i += s.len();
                Ok(v)
            } else {
                Err(())
            }
        }

        fn value(&mut self) -> Result<J, ()> {
            if self.depth >= KEEP && matches!(self.peek(), Some(b'[' | b'{')) {
                return self.skip();
            }
            match self.peek().ok_or(())? {
                b'n' => self.lit(b"null", J::Null),
                b't' => self.lit(b"true", J::Bool),
                b'f' => self.lit(b"false", J::Bool),
                b'"' => Ok(J::Str(self.string()?)),
                b'[' => {
                    self.enter()?;
                    self.i += 1;
                    let mut a = Vec::new();
                    self.ws();
                    if self.peek() == Some(b']') {
                        self.i += 1;
                    } else {
                        loop {
                            self.ws();
                            a.push(self.value()?);
                            self.ws();
                            match self.peek() {
                                Some(b',') => self.i += 1,
                                Some(b']') => {
                                    self.i += 1;
                                    break;
                                }
                                _ => return Err(()),
                            }
                        }
                    }
                    self.depth -= 1;
                    Ok(J::Arr(a))
                }
                b'{' => {
                    self.enter()?;
                    self.i += 1;
                    let mut m = Vec::new();
                    self.ws();
                    if self.peek() == Some(b'}') {
                        self.i += 1;
                    } else {
                        loop {
                            self.ws();
                            if self.peek() != Some(b'"') {
                                return Err(());
                            }
                            let k = self.string()?;
                            self.ws();
                            if self.peek() != Some(b':') {
                                return Err(());
                            }
                            self.i += 1;
                            self.ws();
                            let v = self.value()?;
                            m.push((k, v));
                            self.ws();
                            match self.peek() {
                                Some(b',') => self.i += 1,
                                Some(b'}') => {
                                    self.i += 1;
                                    break;
                                }
                                _ => return Err(()),
                            }
                        }
                    }
                    self.depth -= 1;
                    Ok(J::Obj(m))
                }
                b'-' | b'0'..=b'9' => self.number(),
                _ => Err(()),
            }
        }

        fn enter(&mut self) -> Result<(), ()> {
            self.depth += 1;
            if self.depth > 10000 { Err(()) } else { Ok(()) }
        }

        /// An array or object below `KEEP` levels: checked as `value` checks it, up to Go's limit of 10,000 levels,
        /// but without recursion, so that a deep document cannot overflow the stack, and kept as an empty one of its
        /// kind, as no setting is read that deep.
        fn skip(&mut self) -> Result<J, ()> {
            let kept = if self.peek() == Some(b'[') { J::Arr(Vec::new()) } else { J::Obj(Vec::new()) };
            // the closing bracket of every container that is open
            let mut open = Vec::new();
            loop {
                // at the start of a value
                match self.peek().ok_or(())? {
                    c @ (b'[' | b'{') => {
                        self.enter()?;
                        self.i += 1;
                        let close = if c == b'[' { b']' } else { b'}' };
                        open.push(close);
                        self.ws();
                        if self.peek() != Some(close) {
                            if close == b'}' {
                                self.key()?;
                            }
                            continue;
                        }
                    }
                    _ => {
                        self.value()?;
                    }
                }
                // after a value: close the containers it ends, or go on to the next member
                loop {
                    self.ws();
                    let Some(&close) = open.last() else { return Ok(kept) };
                    match self.peek() {
                        Some(b',') => {
                            self.i += 1;
                            self.ws();
                            if close == b'}' {
                                self.key()?;
                            }
                            break;
                        }
                        Some(c) if c == close => {
                            self.i += 1;
                            open.pop();
                            self.depth -= 1;
                        }
                        _ => return Err(()),
                    }
                }
            }
        }

        /// The key of a member and its colon, with the white space after it.
        fn key(&mut self) -> Result<(), ()> {
            if self.peek() != Some(b'"') {
                return Err(());
            }
            self.string()?;
            self.ws();
            if self.peek() != Some(b':') {
                return Err(());
            }
            self.i += 1;
            self.ws();
            Ok(())
        }

        fn digits(&mut self) -> usize {
            let s = self.i;
            while self.peek().is_some_and(|c| c.is_ascii_digit()) {
                self.i += 1;
            }
            self.i - s
        }

        fn number(&mut self) -> Result<J, ()> {
            if self.peek() == Some(b'-') {
                self.i += 1;
            }
            match self.peek() {
                Some(b'0') => self.i += 1,
                Some(b'1'..=b'9') => {
                    self.digits();
                }
                _ => return Err(()),
            }
            if self.peek() == Some(b'.') {
                self.i += 1;
                if self.digits() == 0 {
                    return Err(());
                }
            }
            if matches!(self.peek(), Some(b'e' | b'E')) {
                self.i += 1;
                if matches!(self.peek(), Some(b'+' | b'-')) {
                    self.i += 1;
                }
                if self.digits() == 0 {
                    return Err(());
                }
            }
            Ok(J::Number)
        }

        fn hex4(&mut self) -> Result<u32, ()> {
            let h = self.b.get(self.i..self.i + 4).ok_or(())?;
            let s = std::str::from_utf8(h).map_err(|_| ())?;
            let v = u32::from_str_radix(s, 16).map_err(|_| ())?;
            if !h.iter().all(u8::is_ascii_hexdigit) {
                return Err(());
            }
            self.i += 4;
            Ok(v)
        }

        fn string(&mut self) -> Result<String, ()> {
            self.i += 1; // "
            let mut out: Vec<u8> = Vec::new();
            loop {
                let c = self.peek().ok_or(())?;
                self.i += 1;
                match c {
                    b'"' => break,
                    b'\\' => {
                        let e = self.peek().ok_or(())?;
                        self.i += 1;
                        let ch = match e {
                            b'"' => '"',
                            b'\\' => '\\',
                            b'/' => '/',
                            b'b' => '\u{8}',
                            b'f' => '\u{c}',
                            b'n' => '\n',
                            b'r' => '\r',
                            b't' => '\t',
                            b'u' => {
                                let u = self.hex4()?;
                                if (0xd800..0xdc00).contains(&u) && self.b[self.i..].starts_with(b"\\u") {
                                    let save = self.i;
                                    self.i += 2;
                                    let l = self.hex4()?;
                                    if (0xdc00..0xe000).contains(&l) {
                                        char::from_u32(0x10000 + ((u - 0xd800) << 10) + (l - 0xdc00))
                                            .unwrap_or('\u{fffd}')
                                    } else {
                                        self.i = save;
                                        '\u{fffd}'
                                    }
                                } else {
                                    char::from_u32(u).unwrap_or('\u{fffd}')
                                }
                            }
                            _ => return Err(()),
                        };
                        let mut buf = [0u8; 4];
                        out.extend_from_slice(ch.encode_utf8(&mut buf).as_bytes());
                    }
                    c if c < 0x20 => return Err(()),
                    c => out.push(c),
                }
            }
            Ok(String::from_utf8_lossy(&out).into_owned())
        }
    }
}
