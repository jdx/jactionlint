//! The port of rule_deprecated_node_runtime.go: the Node.js runtimes of JavaScript actions which GitHub removed, in
//! `runs.using` of an action, in the popular actions at majors that declare one, and in the variables which chose
//! the runtime. It is a policy rule of the pedantic profile: the runner runs such an action on Node.js 24.

use std::collections::HashMap;
use std::sync::{LazyLock, Mutex};

use jactionlint_core::gofmt::{go_quote, go_to_lower};
use jactionlint_data::popular_actions::{popular_action_runtime, popular_actions};
use jactionlint_workflow::ast::{ActionFileRuns, Env, Exec, ExecAction, Job, Step, Workflow};
use jactionlint_workflow::comments::CommentIndex;
use jactionlint_workflow::uses::{UsesKind, UsesRef};
use regex::Regex;

use crate::pass::{Pass, VisitResult};
use crate::rule::{ActionScope, Rule, RuleBase, RuleFactory};
use crate::rules::unpinned_images::config_or_default;
use crate::support::popular::{known_popular_action, resolve_popular_spec};

const ID: &str = "deprecated-node-runtime";

/// `nodeRuntimeRemoved`: what GitHub did to a Node.js runtime of JavaScript actions, by the name `runs.using` has.
fn node_runtime_removed(using: &str) -> Option<&'static str> {
    match using {
        "node12" => Some("Node.js 12 was removed from the runner in 2023"),
        "node16" => Some("Node.js 16 was removed from the runner in 2024"),
        "node20" => Some("Node.js 20 was removed from GitHub Actions on 2026-09-23"),
        _ => None,
    }
}

/// `nodeRuntimeEnvVars`: the variables which chose the runtime of JavaScript actions while GitHub moved from
/// Node.js 20 to Node.js 24, with what each did.
fn node_runtime_env_var(name: &str) -> Option<&'static str> {
    match name {
        "ACTIONS_ALLOW_USE_UNSECURE_NODE_VERSION" => {
            Some("kept the JavaScript actions on Node.js 20 after Node.js 24 became the default on 2026-06-16")
        }
        "FORCE_JAVASCRIPT_ACTIONS_TO_NODE24" => {
            Some("ran the JavaScript actions on Node.js 24 before it became the default on 2026-06-16")
        }
        _ => None,
    }
}

/// `RuleDeprecatedNodeRuntime`.
pub struct RuleDeprecatedNodeRuntime {
    base: RuleBase,
    comments: Option<CommentIndex>,
}

impl Default for RuleDeprecatedNodeRuntime {
    fn default() -> Self {
        Self::new()
    }
}

impl RuleDeprecatedNodeRuntime {
    pub fn new() -> RuleDeprecatedNodeRuntime {
        RuleDeprecatedNodeRuntime {
            base: RuleBase::new(
                ID,
                "Checks for Node.js runtimes which GitHub Actions removed: runs.using of an action, the popular actions at majors that declare one and the variables that chose the runtime",
            ),
            comments: None,
        }
    }

    fn enabled(&self) -> bool {
        config_or_default(self.base.config()).rule_enabled(ID)
    }

    fn check_runs_using(&mut self, r: Option<&ActionFileRuns>) {
        let Some(using) = r.and_then(|r| r.using.as_ref()) else { return };
        let Some(why) = node_runtime_removed(&go_to_lower(&using.value)) else { return };
        self.base.report_id(
            ID,
            using.pos,
            format!(
                "\"runs.using\" of this action is {}, but {why}, so the runner runs the action on Node.js 24 instead of the runtime it declares. declare \"node24\" and test the action on Node.js 24 (GitHub Enterprise Server and old self-hosted runners may still need the old name)",
                go_quote(&using.value)
            ),
        );
    }

    /// `checkEnv`: the variables of an env: section which no longer do anything.
    fn check_env(&mut self, env: Option<&Env>) {
        let Some(env) = env else { return };
        if env.expression.is_some() {
            return;
        }
        for v in env.vars.iter().flat_map(|m| m.values()) {
            if v.name.contains_expression() {
                continue;
            }
            let Some(did) = node_runtime_env_var(&v.name.value) else { continue };
            self.base.report_id(
                ID,
                v.name.pos,
                format!(
                    "environment variable {} no longer does anything: it {did}, and GitHub removed Node.js 20 from GitHub Actions on 2026-09-23, so the runner runs every JavaScript action on Node.js 24. remove it (GitHub Enterprise Server and old self-hosted runners may still read it)",
                    go_quote(&v.name.value)
                ),
            );
        }
    }

    /// `checkUses`: an action of the popular actions data set whose major declares a runtime which GitHub removed.
    fn check_uses(&mut self, a: &ExecAction) {
        let Some(uses) = &a.uses else { return };
        let r = UsesRef::parse(&uses.value);
        if r.kind != UsesKind::Action {
            return;
        }
        let Some(ps) = resolve_popular_spec(&r, Some(uses), self.comments.as_ref(), known_popular_action) else {
            return;
        };
        let runtime = popular_action_runtime(&ps.key).unwrap_or_default();
        let Some(why) = node_runtime_removed(runtime) else { return };
        let mut msg = format!(
            "action {}{} declares the Node.js runtime {} in its metadata, but {why}, so the runner runs the action on Node.js 24 instead of the runtime it declares.",
            go_quote(&uses.value),
            ps.note(),
            go_quote(runtime)
        );
        match newer_popular_major(&ps.key) {
            Some((next, next_runtime)) => {
                msg += &format!(" update the action to {} or newer", go_quote(&next));
                if !next_runtime.is_empty() {
                    msg += &format!(", which declares {}", go_quote(next_runtime));
                }
            }
            None => msg += " update the action to a release that declares \"node24\"",
        }
        self.base.report_id(ID, uses.pos, msg);
    }
}

/// `popularKeyRe`.
static POPULAR_KEY_RE: LazyLock<Regex> = LazyLock::new(|| Regex::new(r"^(.+)@v([0-9]+)(?:\.[0-9]+)*$").unwrap());

/// `newerMajor`: the answer of [`newer_popular_major`] for one key.
type NewerMajor = Option<(String, &'static str)>;

/// `newerMajorCache`: the answers of [`newer_popular_major`] by key.
static NEWER_MAJOR_CACHE: LazyLock<Mutex<HashMap<String, NewerMajor>>> = LazyLock::new(Mutex::default);

/// `newerPopularMajor`: the oldest major version, newer than the one of the key, whose runtime is not a removed
/// one: its spec ("actions/checkout@v5") and the runtime it declares ("node24", empty for an action which does
/// not run JavaScript).
fn newer_popular_major(key: &str) -> NewerMajor {
    if let Some(v) = NEWER_MAJOR_CACHE.lock().unwrap().get(key) {
        return v.clone();
    }
    let n = find_newer_popular_major(key);
    NEWER_MAJOR_CACHE.lock().unwrap().insert(key.to_string(), n.clone());
    n
}

/// `strconv.Atoi` of a run of ASCII digits, which fails on overflow.
fn atoi(s: &str) -> Option<i64> {
    s.parse().ok()
}

fn find_newer_popular_major(key: &str) -> NewerMajor {
    let m = POPULAR_KEY_RE.captures(key)?;
    let (name, cur) = (&m[1], atoi(&m[2])?);
    let prefix = format!("{name}@v");
    let mut best: Option<i64> = None;
    for (k, _) in popular_actions() {
        if !k.starts_with(&prefix) {
            continue; // another action
        }
        let Some(km) = POPULAR_KEY_RE.captures(k) else { continue };
        if &km[1] != name || *k != format!("{}@v{}", &km[1], &km[2]) {
            continue; // not the key of a major version such as "v4.3.6" or "v3-node20"
        }
        let Some(v) = atoi(&km[2]) else { continue };
        if v <= cur || best.is_some_and(|b| v >= b) {
            continue;
        }
        if node_runtime_removed(popular_action_runtime(k).unwrap_or_default()).is_some() {
            continue;
        }
        best = Some(v);
    }
    let spec = format!("{name}@v{}", best?);
    let runtime = popular_action_runtime(&spec).unwrap_or_default();
    Some((spec, runtime))
}

impl Pass for RuleDeprecatedNodeRuntime {
    fn visit_workflow_pre(&mut self, n: &Workflow) -> VisitResult {
        if !self.enabled() {
            return Ok(());
        }
        self.comments = Some(n.comments.clone());
        self.check_env(n.env.as_ref());
        if let Some(a) = &n.action {
            self.check_runs_using(a.runs.as_ref());
        }
        Ok(())
    }

    fn visit_step(&mut self, n: &Step) -> VisitResult {
        if !self.enabled() {
            return Ok(());
        }
        self.check_env(n.env.as_ref());
        if let Some(Exec::Action(a)) = &n.exec {
            self.check_uses(a);
        }
        Ok(())
    }

    fn visit_job_pre(&mut self, n: &Job) -> VisitResult {
        if !self.enabled() {
            return Ok(());
        }
        self.check_env(n.env.as_ref());
        Ok(())
    }
}

impl Rule for RuleDeprecatedNodeRuntime {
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
    new: |_env| vec![Box::new(RuleDeprecatedNodeRuntime::new())],
};

#[cfg(test)]
mod tests;
