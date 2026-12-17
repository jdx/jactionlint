//! Lets untrusted-checkout follow the head of a pull request into local reusable workflows and local composite
//! actions (untrusted_checkout_callers.go). A reusable workflow and a composite action run in the context of the
//! workflow that calls them: the privileged event is the caller's, and the revision is often passed down as an input.
//!
//! The rule judges the callee for each call that can reach it, as sibling workflows are known:
//!
//! - A call counts when the workflow that makes it has a privileged event and the job and step of the call are not
//!   guarded. The caller can itself be a reusable workflow, and then its own callers count too (three levels).
//! - An input counts as untrusted when a counting call gives it a value that names the head of a pull request, or that
//!   reads an input of the caller that is untrusted in the same way.
//!
//! What is not known stays out: a callee that no workflow of the project calls, a call through a composite action
//! that calls another one, a value from a step output or a matrix, and a `uses:` with an expression.

use std::collections::{HashMap, HashSet};
use std::sync::{Arc, LazyLock};

use jactionlint_config::gopath;
use jactionlint_core::gofmt::go_to_lower;
use jactionlint_workflow::ast::{Exec, ExecAction, Job, Step, Workflow};
use jactionlint_workflow::graph::{NodeKind, local_target};
use jactionlint_workflow::{is_action_path, parse_action};
use regex::{Captures, Regex};

use super::guard::{checkout_input_forks_pr, uncovered_untrusted};
use super::toctou::{GateInfo, classify_condition, permission_gate, reruns_on_push};
use super::{Checker, Preds, UntrustedCheckout};
use crate::rules::untrusted::conditions::{
    PermissionGateState, background_done_before, condition_is_guard, events_after_condition, flatten_steps_group,
    is_permission_gate, needed_events, step_runs_after_failure,
};
use crate::rules::untrusted::privileged_events;
use crate::rules::untrusted::siblings::parse_workflow_file;
use crate::support::helpers::untrusted_value;
use crate::support::posture::{PRIVILEGED_TRIGGERS, flatten_steps, step_action};
use crate::support::refs::{ExprRef, string_expr_refs};

use super::comment::issue_number_refs;

/// `maxCallDepth`: how many levels of reusable workflows that call each other are followed.
const MAX_CALL_DEPTH: usize = 3;

/// `callInput`: an input of a callee that a call gives an untrusted value.
#[derive(Debug, Clone, Default)]
pub struct CallInput {
    /// Where the value comes from, for the message: "github.event.pull_request.head.sha by .github/workflows/pr.yaml".
    pub desc: String,
    /// The values the callers pass, for the checks that depend on what the value is.
    pub sources: Vec<String>,
}

/// `callContext`: what one call tells the callee: the privileged events it runs for and the untrusted inputs.
#[derive(Debug, Clone, Default)]
pub struct CallContext {
    /// Privileged events, in the order of `privilegedTriggers`.
    pub events: Vec<String>,
    pub inputs: HashMap<String, CallInput>,
    /// The inputs that the call fills with the number of the pull request that a comment is on, with where it comes
    /// from.
    pub numbers: HashMap<String, String>,
    /// The gates that hold at one moment in front of the call; `rerun` whether the workflow that makes the call runs
    /// again for each push to a pull request.
    pub gates: GateInfo,
    pub rerun: bool,
    /// The values of the inputs that the call gives, as they are written (or the defaults of the callee), by lower
    /// case name.
    pub values: HashMap<String, String>,
}

/// `calleeKey`: the key of the file in the call index, "" when it is neither a workflow nor an action of the project.
/// Paths are made absolute with the working directory of the linter, `cwd`, which is itself made absolute with the
/// working directory of the process when it is relative.
pub fn callee_key(root: Option<&str>, file: &str, cwd: &str) -> String {
    let Some(root) = root else { return String::new() };
    if file.is_empty() {
        return String::new();
    }
    let cwd = if cwd.is_empty() { String::new() } else { gopath::abs(cwd) };
    let abs_of = |p: &str| {
        if gopath::is_abs(p) || cwd.is_empty() { gopath::abs(p) } else { gopath::join(&[&cwd, p]) }
    };
    let root = abs_of(root);
    let mut abs = abs_of(file);
    if !gopath::is_abs(file) {
        // the path is relative to the directory the linter was started in, or to the root of the project
        if std::fs::metadata(&abs).is_err() {
            abs = gopath::join(&[&root, file]);
        }
    }
    let Some(rel) = gopath::rel_slash_inside(&root, &abs) else { return String::new() };
    if is_action_path(&rel) {
        return format!("a:{}", gopath::slash_dir(&rel));
    }
    format!("w:{rel}")
}

/// `valueUntrustedFor`: the value names the head of a pull request in a run of the events: in a run that only a
/// comment starts there is no head in the event, and only a ref built from the number of the issue names one.
fn value_untrusted_for(events: &[String], value: &str) -> Option<String> {
    let has = |e: &str| events.iter().any(|x| x == e);
    if has("pull_request_target") || has("workflow_run") || !has("issue_comment") {
        return untrusted_value(value);
    }
    if value.contains("refs/pull/") {
        return Some(value.to_string());
    }
    None
}

/// `sortedEvents`: the events without repeats in the order of `privilegedTriggers`.
pub fn sorted_events(events: &[String]) -> Vec<String> {
    PRIVILEGED_TRIGGERS.iter().filter(|e| events.iter().any(|x| x == *e)).map(|e| e.to_string()).collect()
}

/// `inputDefaults`: the defaults of the inputs of a reusable workflow or an action, by lower case name.
pub fn input_defaults(w: &Workflow) -> HashMap<String, String> {
    let mut ret = HashMap::new();
    if let Some(e) = w.find_workflow_call_event() {
        for input in e.inputs.iter().flatten() {
            if let Some(d) = &input.default {
                ret.insert(go_to_lower(&input.name.value), d.value.clone());
            }
        }
    }
    if let Some(a) = &w.action {
        for input in &a.inputs {
            if let Some(d) = &input.default {
                ret.insert(go_to_lower(&input.id.value), d.value.clone());
            }
        }
    }
    ret
}

/// `inputsRead`: the names of the inputs that the expressions of the string read (`${{ inputs.ref }}`).
pub fn inputs_read(value: &str) -> Vec<String> {
    inputs_of_refs(&string_expr_refs(value).0)
}

/// `inputsOfRefs`.
pub fn inputs_of_refs(refs: &[ExprRef]) -> Vec<String> {
    refs.iter().filter(|r| r.chain.len() >= 2 && r.chain[0] == "inputs").map(|r| r.chain[1].clone()).collect()
}

/// `mergeInputs`: adds the untrusted inputs of a call to the ones of the file.
pub fn merge_inputs(into: &mut HashMap<String, CallInput>, from: &HashMap<String, CallInput>) {
    for (n, input) in from {
        merge_input(into, n, input.clone());
    }
}

fn merge_input(into: &mut HashMap<String, CallInput>, n: &str, input: CallInput) {
    if let Some(cur) = into.get_mut(n) {
        cur.sources.extend(input.sources);
        return;
    }
    into.insert(n.to_string(), input);
}

/// `reInputExpr`: an expression that only reads an input: inputs.name, INPUTS.Name and inputs['name'].
static RE_INPUT_EXPR: LazyLock<Regex> = LazyLock::new(|| {
    Regex::new(
        r"(?i)\$\{\{[\t\n\f\r ]*inputs(?:\.([a-z_][a-z0-9_-]*)|\[[\t\n\f\r ]*'([^']*)'[\t\n\f\r ]*\])[\t\n\f\r ]*\}\}",
    )
    .unwrap()
});

/// `substituteInputs`: replaces the expressions that only read an input by the value of the input. An input that is
/// not known stays.
pub fn substitute_inputs(v: &str, value: impl Fn(&str) -> Option<String>) -> String {
    RE_INPUT_EXPR
        .replace_all(v, |c: &Captures<'_>| {
            let name = c.get(1).or_else(|| c.get(2)).map_or("", |m| m.as_str());
            value(&go_to_lower(name)).unwrap_or_else(|| c[0].to_string())
        })
        .into_owned()
}

impl Preds {
    /// `inputForksPR`: the string reads an input that every call fills with a value that the protection of
    /// actions/checkout refuses (see `checkoutInputForksPR`).
    pub fn input_forks_pr(&self, name: &str, value: &str) -> bool {
        let mut found = false;
        for input in inputs_read(value) {
            let Some(ti) = self.input_taint.get(&input) else { continue };
            for src in &ti.sources {
                if !checkout_input_forks_pr(name, src) || uncovered_untrusted(name, src) {
                    return false; // a branch that the caller passes beside the commit gets through the protection
                }
            }
            found = true;
        }
        found
    }

    /// `callsForkPR`: every call of the file gives the inputs that the value reads values that make the protection of
    /// actions/checkout refuse the checkout: `refs/pull/${{ inputs.n }}/head` with the number of the pull request of
    /// the event.
    pub fn calls_fork_pr(&self, name: &str, value: &str) -> bool {
        if self.calls.is_empty() || inputs_read(value).is_empty() {
            return false;
        }
        for c in self.calls.iter() {
            let sub = substitute_inputs(value, |n| c.values.get(n).cloned());
            if sub == value || !checkout_input_forks_pr(name, &sub) || uncovered_untrusted(name, &sub) {
                return false;
            }
        }
        true
    }
}

impl Checker<'_> {
    /// `callContexts`: the calls that reach the callee with a privileged event. `depth` counts the reusable workflows
    /// between the callee and the workflow that makes the call.
    pub(super) fn call_contexts(
        &self,
        key: &str,
        depth: usize,
        seen: &mut HashSet<String>,
        defaults: &HashMap<String, String>,
    ) -> Vec<CallContext> {
        let Some(root) = self.root else { return Vec::new() };
        if depth >= MAX_CALL_DEPTH || seen.contains(key) {
            return Vec::new();
        }
        seen.insert(key.to_string());
        let mut ret = Vec::new();
        // The calls of one workflow are next to each other, so the last workflow read is kept and its other calls do
        // not read and parse it again
        let mut last_file = String::new();
        let mut last: Option<Workflow> = None;
        for r in self.sib.call_refs(key) {
            if last.is_none() || last_file != r.file {
                last_file = r.file.clone();
                last = parse_workflow_file(&gopath::join(&[root, &r.file])).ok().flatten();
            }
            let Some(cw) = &last else { continue };
            let Some(job) = cw.jobs.as_ref().and_then(|m| m.get(&r.job)) else { continue };
            let mut step: Option<&Step> = None;
            let mut call: HashMap<String, String> = HashMap::new(); // the values the call passes, by lower case name
            match r.step {
                None => {
                    let Some(wc) = &job.workflow_call else { continue };
                    for (n, input) in wc.inputs.iter().flatten() {
                        call.insert(go_to_lower(n), input.value.value.clone());
                    }
                }
                Some(i) => {
                    let steps = flatten_steps(job.steps.as_deref().unwrap_or_default());
                    let Some(s) = steps.get(i).copied() else { continue };
                    let Some(Exec::Action(a)) = &s.exec else { continue };
                    step = Some(s);
                    for (n, input) in a.inputs.iter().flatten() {
                        call.insert(go_to_lower(n), input.value.value.clone());
                    }
                }
            }

            // the events that the caller runs for: its own, and the ones of the workflows that call it
            let mut events = privileged_events(cw, self.sib);
            let mut outer = Vec::new();
            if cw.find_workflow_call_event().is_some() {
                outer = self.call_contexts(&format!("w:{}", r.file), depth + 1, seen, &input_defaults(cw));
                for c in &outer {
                    events.extend(c.events.iter().cloned());
                }
            }
            let events = events_after_condition(&sorted_events(&events), job.if_.as_ref());
            let mut events = needed_events(cw, job, events, &mut HashSet::new());
            if let Some(s) = step {
                events = events_after_condition(&events, s.if_.as_ref()); // a step that is not for these events is not a call for them
            }
            if events.is_empty() {
                continue;
            }
            // only the callers that run for the events that reach this call pass something down
            outer.retain(|o| o.events.iter().any(|e| events.contains(e)));
            let mut g = self.call_gates(cw, job, step, &events);
            if g.safe {
                continue;
            }
            // the gates of the workflows that call the caller count only when every one of those calls has gates
            let mut outer_gates = GateInfo::default();
            let mut rerun = reruns_on_push(cw);
            for (i, o) in outer.iter().enumerate() {
                outer_gates = if i == 0 { o.gates.clone() } else { outer_gates.both(&o.gates) };
                rerun = rerun || o.rerun;
            }
            if !outer_gates.stale.is_empty() {
                g = g.merge(&outer_gates);
            }
            for (name, dv) in defaults {
                call.entry(name.clone()).or_insert_with(|| dv.clone()); // an input that the call leaves out has its default
            }
            let mut ctx = CallContext { events: events.clone(), gates: g, rerun, ..Default::default() };
            for (name, v) in &call {
                if let Some(what) = value_untrusted_for(&events, v) {
                    merge_input(
                        &mut ctx.inputs,
                        name,
                        CallInput { desc: format!("{what} by {}", r.file), sources: vec![v.clone()] },
                    );
                    continue;
                }
                let refs = string_expr_refs(v).0;
                if let Some(what) = issue_number_refs(&refs)
                    && events.iter().any(|e| e == "issue_comment")
                {
                    ctx.numbers.insert(name.clone(), format!("{what} by {}", r.file));
                }
                // an input of the caller that is untrusted in the context that reaches the caller: the sources of every
                // call that reaches it count
                for o in &outer {
                    for rf in &refs {
                        if rf.chain.len() == 2 && rf.chain[0] == "inputs" {
                            if let Some(input) = o.inputs.get(&rf.chain[1]) {
                                merge_input(
                                    &mut ctx.inputs,
                                    name,
                                    CallInput {
                                        desc: format!("{}, passed on by {}", input.desc, r.file),
                                        sources: input.sources.clone(),
                                    },
                                );
                            }
                            if let Some(d) = o.numbers.get(&rf.chain[1]) {
                                ctx.numbers
                                    .entry(name.clone())
                                    .or_insert_with(|| format!("{d}, passed on by {}", r.file));
                            }
                        }
                    }
                }
            }
            ctx.values = call;
            ret.push(ctx);
        }
        seen.remove(key);
        ret
    }

    /// `callGates`: the gates in front of the job of the call and of the step: the same as for a checkout. A call that
    /// is safe is not a call; the gates that hold at one moment go to the callee.
    fn call_gates(&self, w: &Workflow, job: &Job, step: Option<&Step>, events: &[String]) -> GateInfo {
        let has = |e: &str| events.iter().any(|x| x == e);
        let comment_only = has("issue_comment") && !has("pull_request_target") && !has("workflow_run");
        let mut g = classify_condition(job.if_.as_ref(), comment_only).merge(&self.needed_gates(
            w,
            job,
            events,
            comment_only,
            &mut HashSet::new(),
        ));
        if self.environment_holds(job) {
            g.stale.push("an environment".to_string());
        }
        let Some(step) = step else { return g };
        let mut gate = PermissionGateState::default(); // the permission checks that hold
        let mut stale_gate = PermissionGateState::default(); // and the ones that hold at one moment
        let mut stale = GateInfo::default();
        let (steps, groups) = flatten_steps_group(job.steps.as_deref().unwrap_or_default());
        for (i, s) in steps.iter().enumerate() {
            gate.pass(s, groups[i]);
            stale_gate.pass(s, groups[i]);
            if std::ptr::eq(*s, step) {
                g = g.merge(&classify_condition(s.if_.as_ref(), comment_only));
                // a step that runs after a failure still runs when the permission check failed, and a step beside the
                // check in a parallel group is not behind it
                if !step_runs_after_failure(s) {
                    if gate.holds(groups[i]) {
                        g.safe = true;
                    }
                    if stale_gate.holds(groups[i]) {
                        g = g.merge(&stale);
                    }
                }
                return g;
            }
            if is_permission_gate(s) {
                let pg = permission_gate(comment_only);
                if pg.safe {
                    gate.see(s, groups[i]);
                } else {
                    stale_gate.see(s, groups[i]);
                    stale = stale.merge(&pg);
                }
            }
        }
        g
    }

    /// `localActionCheckouts`: the code of a pull request that a local composite action checks out when the step
    /// calls it. The inputs of the action that the call fills with the head of a pull request (or that it leaves out,
    /// with a default that names it) are untrusted in the steps of the action. The checkout is reported at the step
    /// that calls the action. A step of the action that is guarded, or an action that calls another one, is not
    /// followed.
    ///
    /// A permission check that fails stops the action, and its failure stops the job unless the step `s` that calls
    /// the action continues on error (`continue-on-error` that is true or an expression, which may be). Then the later
    /// steps of the caller run whoever started the job, so what the action checked out before or beside the check is
    /// not behind it. v2 does not look at the step for this.
    pub(super) fn local_action_checkouts(&mut self, s: &Step, e: &ExecAction) -> Vec<UntrustedCheckout> {
        if self.root.is_none() {
            return Vec::new();
        }
        let Some(uses) = &e.uses else { return Vec::new() };
        let Some(t) = local_target(&uses.value) else { return Vec::new() };
        if t.kind != NodeKind::Action {
            return Vec::new();
        }
        let Some(action) = self.read_action(&t.path) else { return Vec::new() };
        if !action.action.as_ref().and_then(|a| a.runs.as_ref()).is_some_and(|r| r.is_composite()) {
            return Vec::new();
        }
        let defaults = input_defaults(&action);
        // the value of an input of the action in this call: what the step passes, or the default of the action
        let value = |name: &str| -> Option<String> {
            if let Some(input) = e.inputs.as_ref().and_then(|m| m.get(name)) {
                return Some(input.value.value.clone());
            }
            defaults.get(name).cloned()
        };
        let subst = |v: &str| substitute_inputs(v, value);
        // the inputs of the action are the taint of its steps, from the values of the call
        let mut local = HashMap::new();
        let mut local_number = HashMap::new();
        let mut names: Vec<&String> = e.inputs.iter().flat_map(|m| m.keys()).collect();
        names.extend(defaults.keys());
        let mut done = HashSet::new();
        for name in names {
            if !done.insert(name) {
                continue;
            }
            let Some(v) = value(name) else { continue };
            if let Some(what) = self.preds.untrusted(&v) {
                local.insert(name.clone(), CallInput { desc: what, sources: vec![v] });
            } else if let Some(what) = self.preds.number_value(&v) {
                local_number.insert(name.clone(), what);
            }
        }
        // the inputs are the ones of the action
        let saved_taint = std::mem::replace(&mut self.preds.input_taint, local);
        let saved_number = std::mem::replace(&mut self.preds.input_number, local_number);
        let saved_calls = std::mem::take(&mut self.preds.calls);

        let continues = s.continue_on_error.as_ref().is_some_and(|c| c.expression.is_some() || c.value);
        let mut ret: Vec<UntrustedCheckout> = Vec::new();
        let mut gate = PermissionGateState::default(); // the permission checks that hold
        let mut stale_gate = PermissionGateState::default(); // and the ones that hold at one moment
        let mut stale = GateInfo::default();
        let comment_only = self.comment_only();
        for j in action.jobs.iter().flat_map(|m| m.values()) {
            let (steps, step_groups) = flatten_steps_group(j.steps.as_deref().unwrap_or_default());
            for (i, cs) in steps.iter().enumerate() {
                let g = step_groups[i];
                gate.pass(cs, g);
                stale_gate.pass(cs, g);
                if is_permission_gate(cs) {
                    // the action fails here for a user who may not write, and so does the step that calls it unless it
                    // continues on error: what the action checked out before or beside the check is then run by the
                    // steps of the caller that run after a failure only. A check that runs in the background fails the
                    // action only when a wait step of the action waits for it
                    let pg = permission_gate(comment_only);
                    let fails = background_done_before(&steps, &step_groups, i, steps.len());
                    if pg.safe {
                        gate.see(cs, g);
                        if fails {
                            for c in &mut ret {
                                c.after_failure = !continues;
                            }
                        }
                    } else {
                        // the check holds at one moment: what was checked out before it is behind it too
                        stale_gate.see(cs, g);
                        stale = stale.merge(&pg);
                        if !continues && fails {
                            for c in &mut ret {
                                c.gates = std::mem::take(&mut c.gates).merge(&pg);
                            }
                        }
                    }
                    continue;
                }
                if gate.holds(g) && !step_runs_after_failure(cs) {
                    continue; // the steps after a permission check only run for a user who may write
                }
                let Some(Exec::Action(ce)) = &cs.exec else { continue };
                if events_after_condition(&self.privileged, cs.if_.as_ref()).is_empty() {
                    continue;
                }
                // a condition that holds at one moment leaves the checkout to the check of the ref; one that holds
                // after the code changes stops it
                let mut step_gate = GateInfo::default();
                if condition_is_guard(cs.if_.as_ref()) {
                    step_gate = classify_condition(cs.if_.as_ref(), comment_only);
                    if step_gate.safe || step_gate.stale.is_empty() {
                        continue;
                    }
                }
                if stale_gate.holds(g) && !step_runs_after_failure(cs) {
                    step_gate = step_gate.merge(&stale);
                }
                if let Some((_, cu)) = step_action(cs)
                    && cu.is_repo_action("actions/checkout")
                    && let Some(mut c) = self.action_checkout(ce, &cu, &action.comments, Some(&subst), Some(uses.pos))
                {
                    c.gates = step_gate;
                    c.after_failure = gate.set && !continues; // after the check or beside it
                    c.what = format!("{} in {}", c.what, t.path);
                    ret.push(c);
                }
            }
        }
        self.preds.input_taint = saved_taint;
        self.preds.input_number = saved_number;
        self.preds.calls = saved_calls;
        ret
    }

    /// `readAction`: the metadata of the action in the directory (relative to the root of the project), `None` if
    /// there is none.
    fn read_action(&mut self, dir: &str) -> Option<Arc<Workflow>> {
        if let Some(w) = self.files.actions.get(dir) {
            return w.clone();
        }
        let root = self.root?;
        let mut w = None;
        for name in jactionlint_workflow::action::ACTION_FILE_NAMES {
            let rel = gopath::join(&[dir, name]);
            if !is_action_path(&rel) {
                continue;
            }
            if let Ok(src) = std::fs::read(gopath::join(&[root, &rel])) {
                // Decoded as the linter and yaml.v4 decode it: UTF-8, or UTF-16 with a byte order mark
                w = jactionlint_yaml::decode_first_document(&src).ok().and_then(|s| parse_action(&s).0).map(Arc::new);
                break;
            }
        }
        self.files.actions.insert(dir.to_string(), w.clone());
        w
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn substitutes_inputs() {
        let v = |n: &str| (n == "ref").then(|| "refs/pull/1/head".to_string());
        assert_eq!(substitute_inputs("${{ inputs.ref }}", v), "refs/pull/1/head");
        assert_eq!(substitute_inputs("${{ INPUTS['Ref'] }}", v), "refs/pull/1/head");
        assert_eq!(substitute_inputs("${{ inputs.other }}", v), "${{ inputs.other }}");
        assert_eq!(
            sorted_events(&["issue_comment".into(), "pull_request_target".into()]),
            ["pull_request_target", "issue_comment"]
        );
    }

    #[test]
    fn callee_keys_use_slashes() {
        // The keys of the call index use `/`; on Windows Rel gives `\`, which must not reach them
        let root = if cfg!(windows) { r"C:\repo" } else { "/repo" };
        let key = |parts: &[&str]| {
            let mut elems = vec![root];
            elems.extend_from_slice(parts);
            callee_key(Some(root), &gopath::join(&elems), "")
        };
        assert_eq!(key(&[".github", "workflows", "ci.yml"]), "w:.github/workflows/ci.yml");
        assert_eq!(key(&[".github", "actions", "a", "action.yml"]), "a:.github/actions/a");
        assert_eq!(key(&["..", "other", ".github", "workflows", "ci.yml"]), "");
    }

    #[test]
    fn callee_keys_with_relative_working_directory() {
        // A relative working directory is made absolute: the root and the file are then both absolute. Before, a
        // file found under the relative directory stayed relative and had no key. Tests run in the crate directory.
        let root = env!("CARGO_MANIFEST_DIR");
        let file = gopath::join(&["rules", "untrusted_checkout", "callers.rs"]);
        assert_eq!(callee_key(Some(root), &file, "src"), "w:src/rules/untrusted_checkout/callers.rs");
        // a relative root is made absolute with the working directory too
        let cwd = std::env::current_dir().unwrap().to_string_lossy().into_owned();
        let abs = gopath::join(&[&cwd, "src", "rules", "mod.rs"]);
        assert_eq!(callee_key(Some("."), &abs, "src"), "w:rules/mod.rs");
    }
}
