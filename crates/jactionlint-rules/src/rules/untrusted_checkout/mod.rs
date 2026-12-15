//! The port of rule_untrusted_checkout.go: pull_request_target, workflow_run and issue_comment workflows that check
//! out the code of a pull request (or of the run that triggered the workflow) and then run it. Those events run with a
//! write token and with secrets, so whoever opened the pull request can use them.
//!
//! v2 judges each job in `VisitJobPre` with the workflow it kept in `VisitWorkflowPre`. The port judges all jobs in
//! [`Pass::visit_workflow_pre`], where it can hold the workflow, with a [`Checker`] for the file. The jobs are judged
//! one by one, as v2 does, and nothing is carried from one job to the next but the files read.

pub mod callers;
pub mod comment;
pub mod flow;
pub mod guard;
pub mod sources;
pub mod toctou;

use std::collections::{HashMap, HashSet};

use jactionlint_config::Config;
use jactionlint_core::gofmt::{go_equal_fold, go_quote, go_to_lower};
use jactionlint_expr::{CompareOpKind, ExprNode, LogicalOpKind};
use jactionlint_shell::runscript::Command;
use jactionlint_workflow::ast::{Exec, ExecAction, Input, Job, Pos, Step, Str, Workflow};
use jactionlint_workflow::comments::CommentIndex;
use jactionlint_workflow::uses::{UsesKind, UsesRef};

use super::untrusted::code::{default_workdir, normalize_dir, step_runs_code, step_workdir};
use super::untrusted::conditions::{
    PermissionGateState, condition_is_guard, events_after_condition, flatten_steps_group, go_space, is_permission_gate,
    needed_events, step_runs_after_failure,
};
use super::untrusted::siblings::SiblingWorkflows;
use super::untrusted::{privileged_events, rule_enabled};
use crate::pass::{Pass, VisitResult};
use crate::rule::{ActionScope, Rule, RuleBase, RuleFactory};
use crate::support::environment_gate::{EnvironmentGates, no_gate};
use crate::support::posture::{action_input, flatten_steps, step_action};
use crate::support::refs::{chain_of, condition_exprs};
use crate::support::run_context::analyze_run;
use callers::{CallContext, CallInput, callee_key, input_defaults, merge_inputs, sorted_events};
use flow::{
    Files, MAX_SCRIPT_DEPTH, Pred, RevTaint, carry_env, env_descs, fetched_names, first_work_tree, follow_script,
    git_checkout_verb, names_pull_ref, script_path, words_name, work_tree_verb,
};
use guard::{CheckoutEvents, checkout_guard_events, checkout_input_forks_pr, uncovered_untrusted, version_of_checkout};
use sources::{RefKind, RefSource};
use toctou::{
    GateInfo, classify_condition, dispatch_inputs, job_removes_label, permission_gate, reruns_on_push, source_of,
    step_verifies_revision,
};

/// `RuleUntrustedCheckout`: reports privileged workflows that run the code of a pull request.
pub struct RuleUntrustedCheckout {
    base: RuleBase,
    root: Option<String>,
    /// The workflows of the project, read for this file (v2 shares them between the files, see docs/rust-port.md).
    siblings: SiblingWorkflows,
    /// The file being linted, and the working directory it is relative to.
    path: String,
    cwd: String,
    /// Whether the environment of a job holds it back, with the online checks (see `EnvironmentGates`).
    gates: Option<EnvironmentGates>,
    /// The script files and composite actions read.
    files: Files,
}

impl RuleUntrustedCheckout {
    /// `NewRuleUntrustedCheckout`: the root of the project can be `None`.
    pub fn new(project_root: Option<&str>, path: &str, cwd: &str) -> RuleUntrustedCheckout {
        RuleUntrustedCheckout {
            base: RuleBase::new(
                "untrusted-checkout",
                "Checks that privileged workflows do not run the code of a pull request",
            ),
            root: project_root.map(str::to_string),
            siblings: SiblingWorkflows::new(project_root),
            path: path.to_string(),
            cwd: cwd.to_string(),
            gates: None,
            files: Files::new(project_root),
        }
    }
}

/// What the predicates of the rule read: whether a value names the head of a pull request depends on the events of
/// the step and on what the callers pass.
#[derive(Default)]
pub struct Preds {
    /// A comment starts the workflow (issue_comment, or the dispatch of a pull request).
    pub comment: bool,
    /// `gh pr checkout` is a checkout of a pull request whatever it is given: the workflow has an event that carries
    /// the head of a pull request.
    pub gh_any: bool,
    /// The inputs that the calls fill with the head of a pull request.
    pub input_taint: HashMap<String, CallInput>,
    /// The inputs that the calls fill with the number of the pull request that a comment is on.
    pub input_number: HashMap<String, String>,
    /// The inputs of the workflow_dispatch event that hold the number of a pull request (pedantic only).
    pub dispatch: Vec<String>,
    /// The steps of the job that have an id and run an action, by id: the lower case name of the action.
    pub step_actions: HashMap<String, String>,
    /// The calls of the file as a reusable workflow or composite action that reach it with a privileged event.
    pub calls: Vec<CallContext>,
}

impl Preds {
    /// `commandChecksOutUntrusted`: the command brings the code of a pull request into the workspace: `gh pr
    /// checkout` or a git command whose arguments name the head of the pull request. In a workflow that only a comment
    /// starts, `gh pr checkout` counts when it is given the number of the pull request that was commented on.
    pub fn command_checks_out_untrusted(
        &self,
        c: &Command,
        env_names: &HashSet<String>,
        number: Option<&mut RevTaint<'_, '_>>,
    ) -> Option<String> {
        match c.name.as_str() {
            "gh" => {
                if c.verb() == "pr" && c.sub(1) == "checkout" {
                    if self.gh_any {
                        return Some("gh pr checkout".to_string());
                    }
                    if let Some(number) = number {
                        for w in &c.words {
                            if !number.word_at(Some(w), c.loc.offset).is_empty() {
                                return Some("gh pr checkout".to_string());
                            }
                        }
                    }
                }
                None
            }
            "git" => {
                if !git_checkout_verb(c.verb()) {
                    return None;
                }
                self.command_names_untrusted(c, env_names)
            }
            _ => None,
        }
    }

    /// `commandNamesUntrusted`: a word of the command names the head of a pull request.
    pub fn command_names_untrusted(&self, c: &Command, env_names: &HashSet<String>) -> Option<String> {
        for w in &c.words {
            for e in &w.exprs {
                if let Some(what) = self.untrusted(&format!("${{{{ {e} }}}}")) {
                    return Some(what);
                }
            }
            for v in &w.vars {
                if env_names.contains(v) {
                    return Some(format!("${v}"));
                }
            }
            if names_pull_ref(&w.value) {
                return Some(w.value.clone());
            }
        }
        None
    }
}

/// `pendingFetch`: a `git fetch` of a revision of a pull request whose script does not put it in the working tree. A
/// later step can: `git checkout FETCH_HEAD`, or `git checkout pr` for `git fetch origin <head>:pr`.
#[derive(Debug, Clone)]
struct PendingFetch {
    pos: Pos,
    what: String,
    /// What the revision is called afterwards: FETCH_HEAD and the destinations of the refspecs.
    names: Vec<String>,
}

/// `untrustedCheckout`: a step that puts code which someone else controls in the workspace.
#[derive(Debug, Clone, Default)]
pub struct UntrustedCheckout {
    pos: Pos,
    /// The values that make up the ref, each with its kind.
    sources: Vec<RefSource>,
    /// The privileged events that the step of the checkout runs for.
    events: Vec<String>,
    /// The reference that makes the code untrusted.
    what: String,
    /// Where the code is, "" for the root of the workspace.
    dir: String,
    /// Where the checkout command starts in the script of a run step. Commands before it do not see the code.
    offset: isize,
    /// What runs the code already, when the script file that does the checkout runs it itself.
    how: String,
    /// actions/checkout refuses this checkout for a pull request from a fork.
    guarded: bool,
    /// The gates that hold at one moment in front of the checkout.
    gates: GateInfo,
    /// A later step checks the commit that was checked out.
    verified: bool,
    /// A step runs the checkout, but not one that the rule counts.
    ran: bool,
    /// The checkout is behind a failed permission check of an action.
    after_failure: bool,
    /// Why a checkout that the protection could cover is not guarded.
    note: String,
}

/// `mergedCommits`: the contexts of a pull request that name a commit that cannot change after the pull request was
/// merged.
const MERGED_COMMITS: [&str; 2] = ["github.event.pull_request.head.sha", "github.event.pull_request.merge_commit_sha"];

impl UntrustedCheckout {
    /// `immutable`: the code is only commits of the pull request that was merged.
    fn immutable(&self) -> bool {
        !self.sources.is_empty()
            && self.sources.iter().all(|s| s.kind == RefKind::Commit && MERGED_COMMITS.contains(&s.text.as_str()))
    }
}

/// `conditionRequiresMerged`: the condition is only true for a pull request that was merged:
/// `github.event.pull_request.merged == true` (or the context alone), alone or in a conjunction.
fn condition_requires_merged(s: Option<&Str>) -> bool {
    let (exprs, ok) = condition_exprs(s);
    s.is_some() && ok && exprs.len() == 1 && expr_requires_merged(&exprs[0])
}

fn expr_requires_merged(e: &ExprNode) -> bool {
    match e {
        ExprNode::LogicalOp { kind, left, right } => {
            if *kind == LogicalOpKind::And {
                expr_requires_merged(left) || expr_requires_merged(right)
            } else {
                expr_requires_merged(left) && expr_requires_merged(right)
            }
        }
        ExprNode::CompareOp { kind, left, right } => {
            if *kind != CompareOpKind::Eq {
                return false;
            }
            let other = if is_merged_context(right) {
                left
            } else if is_merged_context(left) {
                right
            } else {
                return false;
            };
            matches!(**other, ExprNode::Bool { value: true, .. })
        }
        _ => is_merged_context(e),
    }
}

fn is_merged_context(e: &ExprNode) -> bool {
    let (chain, _, ok) = chain_of(e);
    ok && chain.len() == 4
        && chain[0] == "github"
        && chain[1] == "event"
        && chain[2] == "pull_request"
        && chain[3] == "merged"
}

/// `anyCheckoutOption`: the option any-checkout is on: when set, as it says, otherwise under the pedantic profile.
fn any_checkout_option(c: Option<&Config>) -> bool {
    let Some(c) = c else { return false };
    if let Some(v) = c.rule_option_bool("untrusted-checkout", "any-checkout") {
        return v;
    }
    c.profile == Some(jactionlint_config::registry::Profile::Pedantic)
}

/// `checkoutOptOutInput`: the `allow-unsafe-pr-checkout` input of an `actions/checkout` step that turns the
/// protection off, or may do so, while the step checks out a ref or a repository that is not a constant.
fn checkout_opt_out_input(s: &Step) -> Option<&Input> {
    let Some(Exec::Action(e)) = &s.exec else { return None };
    let (_, u) = step_action(s)?;
    if !u.is_repo_action("actions/checkout") {
        return None;
    }
    let inputs = e.inputs.as_ref()?;
    let opt = inputs.get("allow-unsafe-pr-checkout")?;
    if !checkout_opt_out(&opt.value.value) {
        return None;
    }
    for name in ["ref", "repository"] {
        if let Some(input) = inputs.get(name)
            && (input.value.value.contains("${{") || input.value.value.contains("refs/pull/"))
        {
            return Some(opt);
        }
    }
    None
}

/// `checkoutOptOut`: the value of `allow-unsafe-pr-checkout` turns the protection off or may do so: true, or an
/// expression that is not known to be false.
fn checkout_opt_out(v: &str) -> bool {
    let v = v.trim_matches(go_space);
    v.contains("${{") || go_equal_fold(v, "true")
}

/// `tokenIsAbsent`: the job sets "permissions: {}", so GITHUB_TOKEN is created with no scope at all.
fn token_is_absent(w: &Workflow, j: &Job) -> bool {
    let p = j.permissions.as_ref().or(w.permissions.as_ref());
    p.is_some_and(|p| p.all.is_none() && p.scopes.as_ref().is_none_or(|s| s.is_empty()))
}

/// `tokenIsReadOnly`: the job sets permissions and none of them is write.
fn token_is_read_only(w: &Workflow, j: &Job) -> bool {
    let Some(p) = j.permissions.as_ref().or(w.permissions.as_ref()) else { return false };
    let scopes = p.scopes.as_ref().map_or(0, |s| s.len());
    if p.all.is_none() && scopes == 0 {
        return false;
    }
    if let Some(all) = &p.all
        && !go_equal_fold(&all.value, "read-all")
    {
        return false;
    }
    p.scopes
        .iter()
        .flat_map(|m| m.values())
        .all(|sc| go_equal_fold(&sc.value.value, "read") || go_equal_fold(&sc.value.value, "none"))
}

/// The judgment of one file: the state that v2 keeps in the rule between `VisitWorkflowPre` and `VisitJobPre`.
pub struct Checker<'a> {
    base: &'a mut RuleBase,
    root: Option<&'a str>,
    sib: &'a SiblingWorkflows,
    gates: Option<&'a EnvironmentGates>,
    files: &'a mut Files,
    wf: &'a Workflow,
    job: Option<&'a Job>,
    preds: Preds,
    privileged: Vec<String>,
    /// The privileged events of the workflow; `privileged` are those that the job or step being judged runs for.
    all_privileged: Vec<String>,
    /// The fetches of an untrusted revision in the steps before the current one that no command has put in the
    /// working tree yet. A fetch that was used is `None`.
    fetches: Vec<Option<PendingFetch>>,
    /// The variables that earlier steps of the job wrote to $GITHUB_ENV with an untrusted value, with where the value
    /// comes from.
    carried: HashMap<String, String>,
    /// The variables that earlier steps wrote to $GITHUB_ENV with the number of the pull request that a comment is on.
    carried_num: HashMap<String, String>,
    /// The job being checked has an environment, which is trusted unless the gates say it is no gate.
    env_job: bool,
    /// Which events of the workflow the protection of actions/checkout covers.
    guard: CheckoutEvents,
    /// What the file is ("reusable workflow" or "composite action") when its callers are not all known, "" otherwise.
    callee: &'static str,
    /// The inputs of the job being judged that `report_opt_out` reported for the known events.
    reported: HashSet<*const Input>,
    /// The workflow runs again for each push to a pull request, so that a label stays.
    label_rerun: bool,
    /// The gates in front of every call that reaches the reusable workflow or action being checked.
    callee_gates: GateInfo,
    /// A checkout that nothing visibly runs is reported too (the option any-checkout).
    any_checkout: bool,
    /// The pedantic checks run: a checkout that actions/checkout refuses for a fork is reported too.
    loose: bool,
}

impl<'a> Checker<'a> {
    /// `VisitWorkflowPre`.
    fn workflow(&mut self, n: &Workflow, path: &str, cwd: &str) {
        let w = self.wf;
        self.privileged = privileged_events(n, self.sib);
        let mut callee_known = false;
        let reusable = n.find_workflow_call_event().is_some();
        if reusable || n.action.is_some() {
            // a reusable workflow and a composite action run for the events of the workflows that call them
            let key = callee_key(self.root, path, cwd);
            if !key.is_empty() {
                let mut calls = self.call_contexts(&key, 0, &mut HashSet::new(), &input_defaults(n));
                // the message names the call that nothing holds back first
                calls.sort_by_key(|c| c.gates.stale.len());
                let mut events = self.privileged.clone();
                for c in &calls {
                    events.extend(c.events.iter().cloned());
                    merge_inputs(&mut self.preds.input_taint, &c.inputs);
                    for (name, d) in &c.numbers {
                        self.preds.input_number.entry(name.clone()).or_insert_with(|| d.clone());
                    }
                }
                // the gates in front of the calls hold the callee back when every call has them and nothing else
                // starts it
                let gated = !calls.is_empty() && (n.action.is_some() || self.privileged.is_empty());
                for (i, c) in calls.iter().enumerate() {
                    self.callee_gates = if i == 0 { c.gates.clone() } else { self.callee_gates.both(&c.gates) };
                    self.label_rerun = self.label_rerun || c.rerun;
                }
                if !gated || self.callee_gates.stale.is_empty() {
                    self.callee_gates = GateInfo::default();
                }
                self.privileged = sorted_events(&events);
                callee_known = !calls.is_empty()
                    && (n.action.as_ref().and_then(|a| a.callers.as_ref()).is_some_and(|c| c.known())
                        || n.caller_events.as_ref().is_some_and(|c| c.known));
                self.preds.calls = calls;
            }
        }
        // A reusable workflow or a composite action that no event of its own and no workflow of the repository
        // starts: what calls it is not known (see report_callee_opt_outs)
        let mut callers_known = n.caller_events.as_ref().is_some_and(|c| c.known);
        if let Some(callers) = n.action.as_ref().and_then(|a| a.callers.as_ref())
            && callers.known()
        {
            // a caller without events is a reusable workflow that nothing calls
            callers_known = callers.callers.iter().all(|c| !c.events.is_empty());
        }
        self.all_privileged = self.privileged.clone();
        self.guard = checkout_guard_events(n, &self.privileged, self.sib, callee_known);
        // An event that is known says nothing about the callers that are not
        self.callee = "";
        if !callers_known {
            if n.action.is_some() {
                self.callee = "composite action";
            } else if reusable {
                self.callee = "reusable workflow";
            }
        }
        self.loose = self.base.pedantic("untrusted-checkout");
        self.any_checkout = any_checkout_option(self.base.config());
        self.label_rerun = self.label_rerun || reruns_on_push(n);
        if self.loose {
            // a maintainer who dispatches the workflow for the number of a pull request
            self.preds.dispatch = dispatch_inputs(n);
            if !self.preds.dispatch.is_empty() {
                self.all_privileged.push("workflow_dispatch".to_string());
            }
        }
        self.set_events(self.all_privileged.clone());
        for j in w.jobs.iter().flat_map(|m| m.values()) {
            self.visit_job(j);
        }
    }

    /// `setEvents`: the privileged events that the job or step being judged can run for.
    fn set_events(&mut self, events: Vec<String>) {
        let has = |e: &str| events.iter().any(|x| x == e);
        self.preds.comment = has("issue_comment") || has("workflow_dispatch");
        self.preds.gh_any = has("pull_request_target") || has("workflow_run");
        self.privileged = events;
    }

    /// `commentOnly`: a comment is the only event of the job that is privileged: then who commented is not who
    /// wrote the code.
    fn comment_only(&self) -> bool {
        self.preds.comment && !self.preds.gh_any
    }

    /// `VisitJobPre`.
    fn visit_job(&mut self, n: &'a Job) {
        if self.callee.is_empty() {
            self.judge_job(n);
            return;
        }
        // after the known events have reported theirs
        self.reported.clear();
        self.judge_job(n);
        self.report_callee_opt_outs(n);
    }

    /// The gates of the job for the events being judged (`runningFor`).
    fn running_for(&self, n: &Job, comment: bool) -> GateInfo {
        self.own_gates(n, comment, false)
            .merge(&self.needed_gates(self.wf, n, &self.privileged, comment, &mut HashSet::new()))
            .merge(&self.callee_gates)
    }

    fn judge_job(&mut self, n: &'a Job) {
        let w = self.wf;
        let events = events_after_condition(&self.all_privileged, n.if_.as_ref());
        self.set_events(needed_events(w, n, events, &mut HashSet::new()));
        if self.privileged.is_empty() {
            return;
        }
        // A gate that holds after the code changes stops the job. One that holds at one moment leaves the job to the
        // check for a ref that can change. The gates are judged for the events of the step: a comment is judged
        // differently from a pull request.
        // The reviewers of an environment decide, unless the online checks find that there are none
        self.env_job = n.environment.as_ref().is_some_and(|e| e.name.is_some());
        let co = self.comment_only();
        let mut job_running: HashMap<bool, GateInfo> = HashMap::new();
        let running = self.running_for(n, co);
        job_running.insert(co, running.clone());
        if running.safe
            && (co || !self.privileged.iter().any(|e| e == "issue_comment") || self.running_for(n, true).safe)
        {
            return;
        }
        // The checkouts which no step has run the code of yet, by the directory they put it in
        self.job = Some(n);
        self.fetches.clear();
        self.carried.clear();
        self.carried_num.clear();
        self.preds.step_actions.clear();
        for s in flatten_steps(n.steps.as_deref().unwrap_or_default()) {
            if let Some((_, u)) = step_action(s)
                && let Some(id) = &s.id
                && !id.value.is_empty()
                && u.kind == UsesKind::Action
            {
                self.preds.step_actions.insert(go_to_lower(&id.value), go_to_lower(&u.canonical_name()));
            }
        }
        let removes_label = job_removes_label(n);
        let mut gate = PermissionGateState::default(); // the permission checks
        let job_events = self.privileged.clone();
        let mut pending: HashMap<String, Vec<UntrustedCheckout>> = HashMap::new();
        let mut dirs: Vec<String> = Vec::new(); // the keys of pending in the order they were added
        let job_merged = condition_requires_merged(n.if_.as_ref());
        let default_wd = default_workdir(w.defaults.as_ref(), n);
        let (steps, groups) = flatten_steps_group(n.steps.as_deref().unwrap_or_default());
        for (i, s) in steps.iter().copied().enumerate() {
            gate.pass(s, groups[i]);
            if is_permission_gate(s) {
                gate.see(s, groups[i]); // the steps of a parallel group beside the check are not behind it
                continue;
            }
            let step_events = events_after_condition(&job_events, s.if_.as_ref());
            if step_events.is_empty() {
                continue; // the step does not run for the events that this rule judges
            }
            self.set_events(step_events.clone()); // what gh_any, comment and the event of the message say is about this step
            let comment_only = self.comment_only();
            let running = match job_running.get(&comment_only) {
                Some(r) => r.clone(),
                None => {
                    let r = self.running_for(n, comment_only);
                    job_running.insert(comment_only, r.clone());
                    r
                }
            };
            if running.safe {
                continue;
            }
            let mut here = running;
            if gate.holds(groups[i]) && !step_runs_after_failure(s) {
                // the steps after a permission check only run for a user who may write. A step that runs after a
                // failure is not behind the check, whoever is judged.
                let g = permission_gate(comment_only);
                if g.safe {
                    continue;
                }
                here = here.merge(&g);
            }
            let mut step_gate = GateInfo::default();
            if condition_is_guard(s.if_.as_ref()) {
                step_gate = classify_condition(s.if_.as_ref(), comment_only);
                if step_gate.safe || step_gate.stale.is_empty() {
                    continue; // a step a maintainer has to allow neither runs the code nor fetches it
                }
            }
            here = here.merge(&step_gate);
            if removes_label {
                here.label = false;
            }
            if step_verifies_revision(s) {
                for c in pending.values_mut().flatten() {
                    c.verified = true;
                }
            }
            // A step that only runs when the pull request was merged runs code that a maintainer merged, when the
            // code is the immutable commit that was merged
            let merged = job_merged || condition_requires_merged(s.if_.as_ref());
            for dir in &dirs {
                let Some(cs) = pending.get_mut(dir) else { continue };
                if cs.is_empty() {
                    continue;
                }
                let Some(how) = step_runs_code(s, dir, 0, &default_wd) else { continue };
                let mut kept = Vec::new();
                for mut c in std::mem::take(cs) {
                    if merged && c.immutable() {
                        c.ran = true; // a later step that does not need the merge runs it
                        kept.push(c);
                        continue;
                    }
                    if c.after_failure && !step_runs_after_failure(s) {
                        c.ran = true; // the step does not run after the check of the action failed
                        kept.push(c);
                        continue;
                    }
                    if self.report(&c, &how, &here) {
                        continue;
                    }
                    if !step_gate.stale.is_empty() && !step_gate.safe {
                        // the gate of the step lets the code run at one moment and nothing was reported: a later
                        // step that is not behind it can run it too
                        c.ran = true;
                        kept.push(c);
                    }
                }
                pending.insert(dir.clone(), kept);
            }
            if !merged && !here.gated() {
                self.report_opt_out(s);
            }
            for mut c in self.checkouts_of(n, s) {
                if c.sources.is_empty() {
                    c.sources = self.preds.sources_of_description(&c.what); // a command: what describes it
                }
                if merged && c.immutable() {
                    continue; // the code is only checked out, or only run, once it was merged
                }
                if c.guarded && !self.loose {
                    continue; // actions/checkout refuses it for a fork
                }
                c.gates = std::mem::take(&mut c.gates).merge(&here); // the gates of a step of a composite action are there already
                c.events = step_events.clone();
                if !c.how.is_empty() {
                    let how = c.how.clone();
                    self.report(&c, &how, &GateInfo::default());
                    continue;
                }
                if let Some(Exec::Run(run)) = &s.exec
                    && run.run.is_some()
                {
                    // The same script can run the code it fetched
                    let after = usize::try_from(c.offset + 1).unwrap_or(0);
                    if let Some(how) = step_runs_code(s, &c.dir, after, &default_wd) {
                        self.report(&c, &how, &GateInfo::default());
                        continue;
                    }
                }
                if !pending.contains_key(&c.dir) {
                    dirs.push(c.dir.clone());
                }
                pending.entry(c.dir.clone()).or_default().push(c);
            }
        }
        if self.any_checkout {
            // the checkout that nothing visibly runs
            for dir in &dirs {
                for c in pending.get(dir).into_iter().flatten() {
                    self.set_events(c.events.clone()); // the events of the step of the checkout
                    if !self.preds.gh_any {
                        continue;
                    }
                    let (holds, _) = self.environment_gate();
                    if !c.gates.gated() && !holds && !c.ran && !(job_merged && c.immutable()) {
                        self.report_unused(c);
                    }
                }
            }
        }
        self.set_events(job_events);
    }

    /// `reportUnused`: reports a checkout of the code of a pull request that no later step of the job visibly runs.
    fn report_unused(&mut self, c: &UntrustedCheckout) {
        let event = self.privileged[0].clone();
        let msg = format!(
            "this step checks out code from {} ({}) in a {} workflow, and no later step of the job visibly runs it. the code is in the workspace of a job that has secrets, and whatever reads the workspace later (a tool that an action runs, a cache restore, an artifact upload) can use it. {}. check out the base branch and only read the pull request as data",
            source_of(&event),
            c.what,
            go_quote(&event),
            self.privilege_text()
        );
        self.base.report_id("untrusted-checkout", c.pos, msg);
    }

    /// `report`: reports the checkout that the step runs. `runner` are the gates of the step that runs the code. A
    /// gate that holds at one moment only lets the report through for a ref that can change.
    fn report(&mut self, c: &UntrustedCheckout, how: &str, runner: &GateInfo) -> bool {
        let mut g = c.gates.clone().merge(runner);
        if g.safe {
            return false;
        }
        if self.environment_gate().0 {
            g = g.merge(&GateInfo { stale: vec!["an environment".to_string()], ..Default::default() });
        }
        if !g.stale.is_empty() || self.privileged[0] == "workflow_dispatch" {
            return self.report_toctou(c, how, &g);
        }
        let event = self.privileged[0].clone();
        let (source, privileges) = (source_of(&event), self.privilege_text());
        if c.guarded {
            self.base.report_id(
                "untrusted-checkout",
                c.pos,
                format!(
                    "this step checks out code from {source} ({}) in a {} workflow and {how} runs it afterwards, but this version of actions/checkout refuses to check out the code of a pull request from a fork here, so only a pull request from a branch of this repository gets through, and whoever pushes such a branch can write to the repository. {privileges}. if the code of other pull requests is not meant to run, check out the base branch and only read the pull request as data",
                    c.what,
                    go_quote(&event)
                ),
            );
            return true;
        }
        let suffix = if c.note.is_empty() { String::new() } else { format!(". {}", c.note) };
        self.base.report_id(
            "untrusted-checkout",
            c.pos,
            format!(
                "this step checks out code from {source} ({}) in a {} workflow and {how} runs it afterwards. {privileges}. run untrusted code in a \"pull_request\" workflow without secrets, or check out the base branch and only read the pull request as data{suffix}",
                c.what,
                go_quote(&event)
            ),
        );
        true
    }

    /// `privilegeText`: what the code can use in the job being judged.
    fn privilege_text(&self) -> String {
        let mut privileges =
            "the workflow has a write token and secrets, so whoever controls that code can use them".to_string();
        if let Some(job) = self.job {
            if token_is_absent(self.wf, job) {
                privileges = "the job's GITHUB_TOKEN has no permissions (\"permissions: {}\"), but the code still runs on the runner with everything else the job gives it, such as secrets passed to a step and the cache".to_string();
            } else if token_is_read_only(self.wf, job) {
                privileges = "the job's GITHUB_TOKEN can only read, but the code still runs on the runner with everything else the job gives it, such as secrets passed to a step and the cache, and whoever controls it can use them".to_string();
            }
        }
        let (note, ok) = self.environment_note();
        if ok && !note.is_empty() {
            privileges = format!("{privileges}. {note}"); // the online checks found that the environment is no gate
        }
        privileges
    }

    /// `environmentHolds`: the environment of the job holds it back: it does unless the online checks prove that it
    /// has no required reviewers.
    fn environment_holds(&self, job: &Job) -> bool {
        if !job.environment.as_ref().is_some_and(|e| e.name.is_some()) {
            return false;
        }
        match self.gates {
            None => true,
            Some(g) => g.no_gate(job).is_none(),
        }
    }

    /// `environmentGate`: the environment of the job being judged holds it back, and the note that says why it
    /// does not, for the message.
    fn environment_gate(&self) -> (bool, String) {
        if !self.env_job {
            return (false, String::new());
        }
        let (Some(g), Some(job)) = (self.gates, self.job) else { return (true, String::new()) };
        match g.no_gate(job) {
            Some(note) => (false, note),
            None => (true, String::new()),
        }
    }

    /// `environmentNote`: whether a finding of the job is reported, and what the environment adds to the message.
    fn environment_note(&self) -> (String, bool) {
        let (holds, note) = self.environment_gate();
        (note, !holds)
    }

    /// `reportOptOut`: reports an `actions/checkout` step that turns off the protection against the code of fork
    /// pull requests in a workflow whose event the protection covers, when the step checks out a ref or a repository
    /// that is not a constant.
    fn report_opt_out(&mut self, s: &Step) {
        if !self.guard.applies {
            return;
        }
        let Some(opt) = checkout_opt_out_input(s) else { return };
        let (mut gate, ok) = self.environment_note();
        if !ok {
            return; // the reviewers of the environment decide
        }
        if !gate.is_empty() {
            gate = format!(". {gate}");
        }
        self.base.report_id(
            "untrusted-checkout",
            opt.value.pos,
            format!(
                "this step sets \"allow-unsafe-pr-checkout\", which turns off the protection of actions/checkout that refuses to check out the code of a pull request from a fork in a {} workflow. the step then checks out whatever \"ref\" and \"repository\" name, so nothing stops the code of the pull request from reaching a privileged workflow, which has secrets and may have a write token{gate}. remove the input and check out the base branch, or document why the code is safe to run",
                go_quote(&self.privileged[0])
            ),
        );
        self.reported.insert(opt as *const Input);
    }

    /// `reportCalleeOptOuts`: `report_opt_out` for the job of a reusable workflow or a composite action whose callers
    /// are not known. The input does something only in a workflow that the protection covers, so writing it says that
    /// such a workflow is the caller, and the job is judged as the job of one.
    fn report_callee_opt_outs(&mut self, n: &Job) {
        let w = self.wf;
        // the events that the job and the jobs it needs let through, as for the job of a workflow
        let base = ["pull_request_target".to_string(), "workflow_run".to_string()];
        let events = needed_events(w, n, events_after_condition(&base, n.if_.as_ref()), &mut HashSet::new());
        if events.is_empty() || condition_requires_merged(n.if_.as_ref()) {
            return;
        }
        if self.own_gates(n, false, false).gated() {
            return;
        }
        let mut found: Vec<&Input> = Vec::new();
        let mut gate = PermissionGateState::default();
        let (steps, groups) = flatten_steps_group(n.steps.as_deref().unwrap_or_default());
        for (i, s) in steps.iter().copied().enumerate() {
            gate.pass(s, groups[i]);
            if is_permission_gate(s) {
                gate.see(s, groups[i]);
                continue;
            }
            let Some(opt) = checkout_opt_out_input(s) else { continue };
            if self.reported.contains(&(opt as *const Input))
                || jactionlint_config::ignores::is_statically_false(s.if_.as_ref())
                || events_after_condition(&events, s.if_.as_ref()).is_empty()
                || condition_requires_merged(s.if_.as_ref())
            {
                continue;
            }
            if condition_is_guard(s.if_.as_ref()) || (gate.holds(groups[i]) && !step_runs_after_failure(s)) {
                continue;
            }
            found.push(opt);
        }
        if found.is_empty() {
            return;
        }
        // the jobs it needs before its own environment
        if self.needed_gates(w, n, &events, false, &mut HashSet::new()).gated() {
            return;
        }
        // The reviewers of an environment decide, as in a workflow: only an environment that the online checks find
        // to be no gate brings the finding back, and the message says so
        let mut env = String::new();
        if n.environment.as_ref().is_some_and(|e| e.name.is_some()) {
            let Some(note) = no_gate(self.gates, n) else { return };
            env = format!(". {note}");
        }
        for opt in found {
            self.base.report_id(
                "untrusted-checkout",
                opt.value.pos,
                format!(
                    "this step sets \"allow-unsafe-pr-checkout\", which turns off the protection of actions/checkout that refuses to check out the code of a pull request from a fork. the events that reach this {} are not known, but the input does something only in a \"pull_request_target\" or \"workflow_run\" workflow, so it is written to be called from one. the step then checks out whatever \"ref\" and \"repository\" name, so nothing stops the code of the pull request from reaching a privileged workflow, which has secrets and may have a write token{env}. remove the input and check out the base branch, or document why the code is safe to run",
                    self.callee
                ),
            );
        }
    }

    /// `actionCheckout`: judges a step of actions/checkout: the checkout of code that someone else controls, `None`
    /// if it is not one. `subst` turns a value of the step into what it is in the run (`None` for itself). `pos` is
    /// where to report, `None` for the value of the input.
    fn action_checkout(
        &self,
        e: &ExecAction,
        u: &UsesRef,
        comments: &CommentIndex,
        subst: Option<&dyn Fn(&str) -> String>,
        pos: Option<Pos>,
    ) -> Option<UntrustedCheckout> {
        let sub = |v: &str| subst.map_or_else(|| v.to_string(), |f| f(v));
        let dir = action_input(e, "path").map(|p| normalize_dir(&sub(p))).unwrap_or_default();
        let mut found: Option<UntrustedCheckout> = None;
        let mut forks = false;
        for name in ["ref", "repository"] {
            let Some(input) = e.inputs.as_ref().and_then(|m| m.get(name)) else { continue };
            // the protection is decided for the value that the step gets
            let v = &input.value.value;
            let s = sub(v);
            if (checkout_input_forks_pr(name, v)
                || checkout_input_forks_pr(name, &s)
                || self.preds.input_forks_pr(name, v)
                || self.preds.calls_fork_pr(name, v))
                && !uncovered_untrusted(name, &s)
            {
                forks = true;
            }
            if found.is_some() {
                continue;
            }
            if let Some(what) = self.preds.untrusted_str(&input.value) {
                found = Some(UntrustedCheckout {
                    pos: pos.unwrap_or(input.value.pos),
                    what,
                    dir: dir.clone(),
                    sources: self.preds.ref_sources_of_value(v, subst),
                    ..Default::default()
                });
            }
        }
        let mut found = found?;
        if forks && self.guard.all {
            let comment = e.uses.as_ref().and_then(|u| comments.inline(u.pos.line));
            let ver = version_of_checkout(u, comment);
            let opt_out = e
                .inputs
                .as_ref()
                .and_then(|m| m.get("allow-unsafe-pr-checkout"))
                .is_some_and(|o| checkout_opt_out(&sub(&o.value.value)));
            if opt_out {
            } else if ver.guarded {
                found.guarded = true;
            } else if ver.known && !ver.floor.is_empty() {
                found.note = format!(
                    "the pinned actions/checkout ({}) predates the protection that refuses the code of a fork pull request here, upgrade to {} or later",
                    ver.text, ver.floor
                );
            } else if ver.known {
                found.note = format!(
                    "the pinned actions/checkout ({}) has no protection that refuses the code of a fork pull request, upgrade to v7 or to a release of a supported major version that has it",
                    ver.text
                );
            }
        }
        Some(found)
    }

    /// `checkoutsOf`: the untrusted code that the step checks out.
    fn checkouts_of(&mut self, j: &Job, s: &Step) -> Vec<UntrustedCheckout> {
        match &s.exec {
            Some(Exec::Action(e)) => {
                let Some((_, u)) = step_action(s) else { return Vec::new() };
                if u.kind == UsesKind::Local {
                    return self.local_action_checkouts(s, e);
                }
                if !u.is_repo_action("actions/checkout") {
                    return Vec::new();
                }
                self.action_checkout(e, &u, &self.wf.comments, None, None).into_iter().collect()
            }
            Some(Exec::Run(e)) => {
                let Some(run) = analyze_run(Some(e)) else { return Vec::new() };
                self.run_checkouts(j, s, e.run_pos.unwrap_or(s.pos), &run.script)
            }
            _ => Vec::new(),
        }
    }

    /// The `run:` part of `checkoutsOf`.
    fn run_checkouts(
        &mut self,
        j: &Job,
        s: &Step,
        pos: Pos,
        script: &jactionlint_shell::runscript::Script,
    ) -> Vec<UntrustedCheckout> {
        let Checker { preds, files, fetches, carried, carried_num, wf, .. } = self;
        let preds: &Preds = preds;
        // the environment of the step: the env of the workflow and the job, what earlier steps wrote to
        // $GITHUB_ENV, then the env of the step
        let mut process = HashMap::new();
        env_descs(wf.env.as_ref(), &mut process, |v| preds.untrusted_str(v));
        env_descs(j.env.as_ref(), &mut process, |v| preds.untrusted_str(v));
        process.extend(carried.iter().map(|(k, v)| (k.clone(), v.clone())));
        env_descs(s.env.as_ref(), &mut process, |v| preds.untrusted_str(v));
        let mut taint = RevTaint::new(script, process.clone(), Pred::Untrusted(preds));
        if preds.comment && !preds.gh_any {
            // the number of the pull request that a comment is on, for gh pr checkout
            let mut num_env = HashMap::new();
            env_descs(wf.env.as_ref(), &mut num_env, |v| preds.number_str(v));
            env_descs(j.env.as_ref(), &mut num_env, |v| preds.number_str(v));
            num_env.extend(carried_num.iter().map(|(k, v)| (k.clone(), v.clone()))); // what earlier steps wrote
            env_descs(s.env.as_ref(), &mut num_env, |v| preds.number_str(v));
            taint.num = Some(Box::new(RevTaint::number(script, num_env, preds)));
        }
        let mut ret = Vec::new();
        let earlier = fetches.len();
        let workdir = step_workdir(s, &default_workdir(wf.defaults.as_ref(), j));
        for (i, c) in script.commands.iter().enumerate() {
            let off = c.loc.offset;
            let env = if c.name == "git" || c.name == "gh" { taint.names_of(c, off) } else { HashSet::new() };
            let mut fetch_at = off as isize; // where the revision reaches the working tree
            let mut what = preds.command_checks_out_untrusted(c, &env, taint.num.as_deref_mut());
            if let Some(w) = what.take() {
                what = Some(taint.describe(w, off));
            }
            let mut pos = pos;
            if what.is_none() && c.name == "git" && work_tree_verb(c.verb()) {
                // the revision that an earlier step fetched
                for f in fetches[..earlier].iter_mut() {
                    if let Some(pf) = f
                        && words_name(c, &pf.names)
                    {
                        what = Some(pf.what.clone());
                        pos = pf.pos;
                        *f = None;
                        break;
                    }
                }
            }
            if what.is_none() {
                // a script of the repository that puts the fetched revision in the working tree
                if let Some(f) = script_using_fetch(files, c, &workdir, &mut fetches[..earlier], &taint) {
                    // the offset starts one before the command so that the script itself counts as running the code
                    ret.push(UntrustedCheckout {
                        pos: f.pos,
                        what: f.what,
                        offset: off as isize - 1,
                        ..Default::default()
                    });
                }
            }
            if what.is_none() {
                // a script file of the project that checks out a revision it is given, or that it takes from the
                // environment
                if let Some((w, how)) = follow_script(files, preds, &mut taint, c, &process, &workdir, MAX_SCRIPT_DEPTH)
                {
                    // the call itself is not the code that runs
                    ret.push(UntrustedCheckout { pos, what: w, offset: off as isize + 1, how, ..Default::default() });
                    continue;
                }
            }
            if what.is_none()
                && c.name == "git"
                && c.verb() == "fetch"
                && let Some(w) = preds.command_names_untrusted(c, &env)
            {
                // A fetch only downloads the objects: it checks out the code when a later command in the script puts
                // what it fetched in the working tree
                let w = taint.describe(w, off);
                if let Some(k) = first_work_tree(&script.commands[i + 1..]) {
                    what = Some(w);
                    fetch_at = script.commands[i + 1 + k].loc.offset as isize;
                } else {
                    fetches.push(Some(PendingFetch { pos, what: w, names: fetched_names(c) }));
                }
            }
            if let Some(what) = what {
                let dir = if c.name == "git" && c.verb() == "clone" && c.positional.len() > 2 {
                    normalize_dir(c.sub(2))
                } else {
                    String::new()
                };
                ret.push(UntrustedCheckout { pos, what, dir, offset: fetch_at, ..Default::default() });
            }
        }
        let cond = s.if_.is_some();
        let num = taint.num.take();
        carry_env(script, &mut taint, cond, carried);
        if let Some(mut number) = num {
            // the number of the pull request that a comment is on can be carried the same way
            carry_env(script, &mut number, cond, carried_num);
        }
        ret
    }
}

/// `scriptUsingFetch`: the earlier fetch whose revision the script file that the command runs puts in the working
/// tree, which it forgets. The script is read from the project, and only when it names FETCH_HEAD or a destination of
/// the fetch literally in a command that changes the working tree.
fn script_using_fetch(
    files: &mut Files,
    c: &Command,
    workdir: &str,
    earlier: &mut [Option<PendingFetch>],
    t: &RevTaint<'_, '_>,
) -> Option<PendingFetch> {
    if earlier.iter().all(Option::is_none) {
        return None;
    }
    let rel = script_path(c);
    if rel.is_empty() {
        return None;
    }
    let cwd = t.cwd_at(workdir, c.loc.offset)?;
    let script = files.read_script(&cwd, &rel)?;
    for f in earlier.iter_mut() {
        let Some(pf) = f else { continue };
        if script.commands.iter().any(|sc| sc.name == "git" && work_tree_verb(sc.verb()) && words_name(sc, &pf.names)) {
            return f.take();
        }
    }
    None
}

impl Pass for RuleUntrustedCheckout {
    fn visit_workflow_pre(&mut self, n: &Workflow) -> VisitResult {
        if !rule_enabled(self.base.config(), "untrusted-checkout") {
            return Ok(());
        }
        let mut c = Checker {
            base: &mut self.base,
            root: self.root.as_deref(),
            sib: &self.siblings,
            gates: self.gates.as_ref(),
            files: &mut self.files,
            wf: n,
            job: None,
            preds: Preds::default(),
            privileged: Vec::new(),
            all_privileged: Vec::new(),
            fetches: Vec::new(),
            carried: HashMap::new(),
            carried_num: HashMap::new(),
            env_job: false,
            guard: CheckoutEvents::default(),
            callee: "",
            reported: HashSet::new(),
            label_rerun: false,
            callee_gates: GateInfo::default(),
            any_checkout: false,
            loose: false,
        };
        c.workflow(n, &self.path, &self.cwd);
        Ok(())
    }
}

impl Rule for RuleUntrustedCheckout {
    fn base(&self) -> &RuleBase {
        &self.base
    }
    fn base_mut(&mut self) -> &mut RuleBase {
        &mut self.base
    }
}

/// The factory of the rule, which `rule::PORTED` lists.
pub static FACTORY: RuleFactory = RuleFactory {
    name: "untrusted-checkout",
    ids: &["untrusted-checkout"],
    action: ActionScope::CallerDependent,
    action_except: &[],
    new: |env| {
        let mut r = RuleUntrustedCheckout::new(env.project_root, env.path, env.cwd);
        r.gates = EnvironmentGates::new(env, env.rule_debug());
        vec![Box::new(r)]
    },
};
