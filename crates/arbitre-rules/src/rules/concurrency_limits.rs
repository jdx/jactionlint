//! The port of rule_concurrency_limits.go: workflows without a concurrency limit. By default GitHub runs every
//! instance of a workflow at once even when a newer run supersedes the older ones, which wastes runner minutes and
//! can race on artifacts.

use std::sync::{Arc, LazyLock};

use arbitre_core::gofmt::go_to_lower;
use arbitre_core::{Fix, NoFix, NoFixCode};
use arbitre_expr::ExprNode;
use arbitre_fix::source::SrcDoc;
use arbitre_github::OnlineSession;
use arbitre_workflow::ast::{Event, Job, Pos, Str, Workflow, go_space};
use arbitre_workflow::uses::UsesRef;
use regex::bytes::Regex;

use super::concurrency_cancels_release::{CALLER_EVENT, push_scenarios, release_signal};
use super::triggers_util::{config_rule_enabled, tag_filter_matches};
use crate::pass::{Pass, VisitResult};
use crate::rule::{ActionScope, Rule, RuleBase, RuleFactory};
use crate::support::exprs::placeholders;
use crate::support::helpers::{PULL_REQUEST_EVENTS, first_key_line, is_copilot_setup_steps, only_workflow_call};
use crate::support::online::{remote_workflow, remote_workflow_lookup};
use crate::support::refs::{Scenario, job_ids_in_order};
use crate::support::reusable_workflow::LocalReusableWorkflowCache;

const ID: &str = "concurrency-limits";

/// `RuleConcurrencyLimits`.
pub struct RuleConcurrencyLimits {
    base: RuleBase,
    src: Vec<u8>,
    path: String,
    /// The local reusable workflows, read to tell whether a called workflow limits its runs itself.
    local_workflows: Option<Arc<LocalReusableWorkflowCache>>,
    /// The online session, with which the reusable workflows of other repositories are read.
    online: Option<Arc<OnlineSession>>,
}

impl RuleConcurrencyLimits {
    /// `NewRuleConcurrencyLimits`: the source is used to find where to report a workflow without any concurrency
    /// setting. It can be empty.
    pub fn new(path: &str, src: &[u8]) -> RuleConcurrencyLimits {
        RuleConcurrencyLimits {
            base: RuleBase::new(ID, "Checks that workflows limit concurrent runs with \"concurrency:\""),
            src: src.to_vec(),
            path: path.to_string(),
            local_workflows: None,
            online: None,
        }
    }

    /// Whether the job only calls a reusable workflow that declares a top-level `concurrency:` itself, so the call
    /// is limited already. A callee that cannot be read counts as one that does not limit its runs. Remote callees
    /// are read only with --online.
    fn callee_limits(&self, j: &Job) -> bool {
        let Some(uses) = j.workflow_call.as_ref().and_then(|c| c.uses.as_ref()) else { return false };
        if let Some(cache) = &self.local_workflows
            && cache.local_spec_in_repository(&uses.value)
            && let Ok(Some(m)) = cache.find_metadata(&uses.value)
        {
            return m.has_concurrency;
        }
        let Some(online) = &self.online else { return false };
        let r = UsesRef::parse(&uses.value);
        if !remote_workflow_lookup(&r) {
            return false;
        }
        matches!(remote_workflow(online, &r.owner, &r.repo, &r.subpath, &r.reference), Ok(Some(m)) if m.has_concurrency)
    }
}

/// `strings.Fields` joined with single spaces.
fn fields_joined(s: &str) -> String {
    s.split(go_space).filter(|f| !f.is_empty()).collect::<Vec<_>>().join(" ")
}

/// The group, with "-workflow" added until no job of the workflow uses it. The group of a workflow and the groups
/// of its jobs are one namespace and at most one run holds a group, so a job in the group of its own workflow run
/// waits for the run that contains it (GitHub cancels it as a deadlock). GitHub compares the names of groups ignoring
/// case, and the groups are compared in the form of [`group_key`], so that the spacing of an expression does not
/// matter. `${{ github.workflow }}` is the `name:` of the workflow when it has one, so that a job group which names
/// the workflow as a literal (`deploy` in a workflow named `Deploy`) is the same group.
fn unused_group(w: &Workflow, mut group: String) -> String {
    let name = workflow_name(w);
    let used: Vec<String> = w
        .jobs
        .iter()
        .flat_map(|m| m.values())
        .filter_map(|j| j.concurrency.as_ref()?.group.as_ref())
        .map(|g| group_key(&g.value, name))
        .collect();
    while used.contains(&group_key(&group, name)) {
        group += "-workflow";
    }
    group
}

/// What `${{ github.workflow }}` is in a run of the workflow, when it is known: its `name:`. Without a name it is the
/// path of the file in the repository, which a job group hardly names as a literal and which the path that the
/// linter was given need not be, so it is left an expression then.
fn workflow_name(w: &Workflow) -> Option<&str> {
    w.name.as_ref().map(|n| n.value.as_str()).filter(|n| !n.trim_matches(go_space).is_empty() && !n.contains("${{"))
}

/// The form in which [`unused_group`] compares groups: the text in lower case with its runs of white space made one
/// space, and each `${{ }}` written again from its syntax tree by [`canonical_expr`], so that
/// `${{github.ref||github.sha}}` and `${{ github.ref || github.sha }}` are one group. `${{ github.workflow }}` is
/// `workflow`, the name of the workflow, when it is known. Two groups that may differ when the workflow runs can have
/// one key; that only adds "-workflow" to the suggestion. A group with an expression that does not parse is compared
/// by its text.
fn group_key(value: &str, workflow: Option<&str>) -> String {
    let s = Str { value: value.to_string(), ..Default::default() };
    let ph = placeholders(&s);
    if ph.failed {
        return go_to_lower(&fields_joined(&value.replace("{{", "{{ ").replace("}}", " }}")));
    }
    let mut key = String::new();
    let mut last = 0;
    for p in &ph.list {
        key += &value[last..p.after - 3];
        let mut expr = String::new();
        canonical_expr(&p.node, &mut expr);
        match workflow {
            Some(name) if expr == "github.workflow" => key += name,
            _ => {
                key += "${{ ";
                key += &expr;
                key += " }}";
            }
        }
        last = p.after + p.n;
    }
    key += &value[last..];
    go_to_lower(&fields_joined(&key))
}

/// Writes the expression without spaces, with every operation in parentheses and an index that is a string literal as
/// a property (`github['workflow']` is `github.workflow`). Literals are written with their value.
fn canonical_expr(n: &ExprNode, out: &mut String) {
    match n {
        ExprNode::Variable { name, .. } => *out += name,
        ExprNode::Null { .. } => *out += "null",
        ExprNode::Bool { value, .. } => *out += if *value { "true" } else { "false" },
        ExprNode::Int { value, .. } => *out += &value.to_string(),
        ExprNode::Float { value, .. } => *out += &value.to_string(),
        ExprNode::String { value, .. } => {
            *out += "'";
            *out += &value.replace('\'', "''");
            *out += "'";
        }
        ExprNode::ObjectDeref { receiver, property } => {
            canonical_expr(receiver, out);
            *out += ".";
            *out += property;
        }
        ExprNode::ArrayDeref { receiver } => {
            canonical_expr(receiver, out);
            *out += ".*";
        }
        ExprNode::IndexAccess { operand, index } => {
            canonical_expr(operand, out);
            if let ExprNode::String { value, .. } = index.as_ref() {
                // github['workflow'] is github.workflow
                *out += ".";
                *out += &go_to_lower(value);
            } else {
                *out += "[";
                canonical_expr(index, out);
                *out += "]";
            }
        }
        ExprNode::NotOp { operand, .. } => {
            *out += "!(";
            canonical_expr(operand, out);
            *out += ")";
        }
        ExprNode::CompareOp { kind, left, right } => {
            *out += "(";
            canonical_expr(left, out);
            *out += kind.as_str();
            canonical_expr(right, out);
            *out += ")";
        }
        ExprNode::LogicalOp { kind, left, right } => {
            *out += "(";
            canonical_expr(left, out);
            *out += kind.as_str();
            canonical_expr(right, out);
            *out += ")";
        }
        ExprNode::FuncCall { callee, args, .. } => {
            *out += callee;
            *out += "(";
            for (i, a) in args.iter().enumerate() {
                if i > 0 {
                    *out += ",";
                }
                canonical_expr(a, out);
            }
            *out += ")";
        }
    }
}

/// `scheduledMessage`: the advice for a workflow that only a schedule or a manual run starts and that has no
/// concurrency. A run of it is not superseded by a newer commit, so the advice names a group that keeps runs from
/// overlapping and does not suggest "cancel-in-progress: true": a cancelled scheduled run is not started again and
/// can leave its work half done. The fix is never offered, because the right group is the choice of the author.
fn scheduled_message(w: &Workflow, path: &str) -> String {
    let mut group = "${{ github.workflow }}".to_string();
    if calls_reusable_workflow(w) {
        group += &caller_group_suffix(w, path);
    }
    let group = unused_group(w, group);
    let mut msg = format!(
        "workflow has no \"concurrency:\", so a run that a schedule or a person starts executes at the same time as a run that is still going. add a top-level \"concurrency:\" with a \"group:\" such as \"{group}\", so that a new run waits for the running one. do not add \"cancel-in-progress: true\" unless a run can be thrown away without losing work: nothing supersedes such a run, so a cancelled one is not started again. only one run can wait, and a newer run that is waiting replaces the older one that is waiting, so an occurrence can be skipped: add \"queue: max\" (up to 100 runs wait) when every occurrence must run"
    );
    if w.on
        .iter()
        .flatten()
        .any(|e| matches!(e, Event::WorkflowDispatch(d) if d.inputs.as_ref().is_some_and(|i| !i.is_empty())))
    {
        msg += ". for a manual run that takes inputs add them to the group, so that runs with other inputs do not replace each other";
    }
    msg
}

/// `releaseReason`: why the workflow releases or deploys something, `None` when it does not: it runs on the release
/// event or on pushed tags, or a job has an environment or publishes or deploys when the workflow is run by one of
/// its events. cancel-in-progress must not be recommended for such a workflow, see concurrency-cancels-release.
fn release_reason(w: &Workflow) -> Option<String> {
    let on = w.on.as_deref().unwrap_or_default();
    for e in on {
        if let Event::Webhook(ev) = e {
            if ev.hook.value == "release" {
                return Some("it runs for release events".to_string());
            }
            if ev.hook.value == "push" && tag_filter_matches(ev.tags.as_ref()) {
                return Some("it runs for pushed tags".to_string());
            }
        }
    }
    let jobs = w.jobs.as_ref()?;
    for e in on {
        // A push is evaluated in the scenarios of concurrency-cancels-release, which know the ref of the branches of
        // its filter: a job that releases on "github.ref == 'refs/heads/main'" is one for "branches: [main]"
        let scenarios: Vec<Scenario> = match e {
            Event::Webhook(we) if we.hook.value == "push" => push_scenarios(we).into_iter().map(|r| r.sc).collect(),
            _ => {
                let mut event = e.event_name();
                if event == "workflow_call" {
                    event = CALLER_EVENT; // the caller decides what github.event_name is, so no condition on it is known
                }
                vec![Scenario { event: event.to_string(), ..Default::default() }]
            }
        };
        for sc in &scenarios {
            for id in job_ids_in_order(w) {
                if let Some(why) = jobs.get(&id).and_then(|j| release_signal(j, sc)) {
                    return Some(why);
                }
            }
        }
    }
    None
}

/// `pullRequestGroup`: the group that the fix writes: the runs of one pull request cancel each other and nothing else.
const PULL_REQUEST_GROUP: &str = "${{ github.workflow }}-${{ github.event.pull_request.number || github.ref }}";

/// `callerGroupMarker`: what the group of a workflow that calls reusable workflows has in addition: inside a called
/// workflow github.workflow is the name of the caller, so the same expression in both would be one group, and the
/// run of the called workflow would cancel itself (or be cancelled by the caller) at once.
const CALLER_GROUP_MARKER: &str = "-caller";

/// `callsReusableWorkflow`: a job of the workflow calls a reusable workflow with uses:.
fn calls_reusable_workflow(w: &Workflow) -> bool {
    w.jobs.iter().flat_map(|m| m.values()).any(|j| j.workflow_call.is_some())
}

/// `callerAwareGroup`: the group that the advice and the fix write. A workflow that calls reusable workflows gets a
/// group that cannot equal the one of a callee.
///
/// A workflow that is itself called and calls others in turn sees the name of the outermost caller in
/// github.workflow, like its callees do, so the marker has the name of its own file to differ from both.
fn caller_aware_group(w: &Workflow, path: &str) -> String {
    if calls_reusable_workflow(w) {
        return format!(
            "${{{{ github.workflow }}}}{}-${{{{ github.event.pull_request.number || github.ref }}}}",
            caller_group_suffix(w, path)
        );
    }
    PULL_REQUEST_GROUP.to_string()
}

/// `filepath.Base` of a slash-separated path.
fn base_name(p: &str) -> &str {
    if p.is_empty() {
        return ".";
    }
    let t = p.trim_end_matches('/');
    if t.is_empty() {
        return "/";
    }
    t.rsplit('/').next().unwrap_or(t)
}

/// `filepath.Ext`.
fn ext(p: &str) -> &str {
    let last = p.rsplit('/').next().unwrap_or(p);
    last.rfind('.').map_or("", |i| &last[i..])
}

/// `callerGroupSuffix`: the part that a workflow which calls reusable workflows adds to "${{ github.workflow }}" in
/// its group, see [`caller_aware_group`].
fn caller_group_suffix(w: &Workflow, path: &str) -> String {
    if is_reusable_workflow(w) {
        let b = base_name(path);
        let stem = b.strip_suffix(ext(path)).unwrap_or(b);
        if !path.is_empty() && !stem.is_empty() {
            return format!("-{stem}{CALLER_GROUP_MARKER}");
        }
    }
    CALLER_GROUP_MARKER.to_string()
}

/// `isReusableWorkflow`: the workflow can be called with workflow_call.
fn is_reusable_workflow(w: &Workflow) -> bool {
    w.on.iter().flatten().any(|e| matches!(e, Event::WorkflowCall(_)))
}

/// `startedByPullRequest`: the workflow runs for an event of a pull request.
fn started_by_pull_request(w: &Workflow) -> bool {
    w.on.iter().flatten().any(|e| PULL_REQUEST_EVENTS.contains(&e.event_name()))
}

/// `anchorRe`: an anchor or an alias used as a value or a sequence item, and the merge key.
static ANCHOR_RE: LazyLock<Regex> =
    LazyLock::new(|| Regex::new(r"(?m)^[^#\n]*(?:[:-][ \t]+[&*][A-Za-z0-9_-]+|<<[ \t]*:)").unwrap());

/// `fixConcurrencyLimits`: the fix which adds a top-level "concurrency:" that cancels the superseded runs of the same
/// pull request. It is a safe fix, so it is offered only where cancelling cannot hurt:
///
/// - every trigger is an event of a pull request, so there is no push, tag, release or manual run to cancel;
/// - no job releases or deploys anything (an environment, a publish or deploy command or action);
/// - no job has a "concurrency:" of its own;
/// - the file is written in a shape the edit understands: no anchors or aliases, and the "on:" entry is a block the
///   parser and the helpers agree on.
///
/// When there is no fix for a workflow of pull requests the second result says why. A workflow with another trigger
/// is advice only: both results are `None`.
fn fix_concurrency_limits(w: &Workflow) -> (Option<Fix>, Option<NoFix>) {
    let shape = || {
        Some(NoFix {
            code: NoFixCode::UnsupportedShape,
            reason: "the workflow is not written in a way the fix can edit exactly (anchors, aliases or an \"on:\" it does not understand), add the top-level \"concurrency:\" by hand".to_string(),
            option: String::new(),
        })
    };
    let on = w.on.as_deref().unwrap_or_default();
    if on.is_empty() {
        return (None, shape());
    }
    if on.iter().any(|e| !PULL_REQUEST_EVENTS.contains(&e.event_name())) {
        // Advice only: the fix is made for pull requests, and whether a push, a tag or a manual run may cancel the
        // older ones is a decision the rule leaves to the person
        return (None, None);
    }
    let sc = Scenario { event: "pull_request".to_string(), ..Default::default() };
    for j in w.jobs.iter().flat_map(|m| m.values()) {
        if j.concurrency.is_some() || release_signal(j, &sc).is_some() {
            return (
                None,
                Some(NoFix {
                    code: NoFixCode::NeedsJudgment,
                    reason: "a job has a \"concurrency:\" of its own or releases or deploys something, so cancelling superseded runs is a decision. choose the group and cancel-in-progress by hand".to_string(),
                    option: String::new(),
                }),
            );
        }
    }
    let src = w.source.as_bytes();
    let Some(d) = SrcDoc::new(src) else { return (None, shape()) };
    if ANCHOR_RE.is_match(src) {
        return (None, shape());
    }
    if d.top_level_key("concurrency").is_some() {
        return (None, shape()); // the parser did not see it, so the shape is not understood
    }
    let Some((line, indent, inline)) = d.top_level_key("on").or_else(|| d.top_level_key("\"on\"")) else {
        return (None, shape());
    };
    if inline.starts_with('&') || inline.starts_with('*') {
        return (None, shape());
    }
    let Some(end) = d.entry_end(line, indent, &inline) else { return (None, shape()) };
    if (inline.starts_with('{') || inline.starts_with('[')) && end != line {
        return (None, shape()); // a flow collection over several lines
    }
    let pad = " ".repeat(indent);
    let unit = " ".repeat(d.indent_unit());
    let lines = [
        String::new(), // a blank line separates the block from "on:"
        format!("{pad}concurrency:"),
        format!("{pad}{unit}group: {}", caller_aware_group(w, "")),
        format!("{pad}{unit}cancel-in-progress: true"),
    ];
    (
        Some(Fix {
            description: "Add concurrency that cancels superseded runs of the same pull request".to_string(),
            unsafe_: false,
            edits: vec![d.insert_after_line(end, &lines)],
        }),
        None,
    )
}

static ON_KEY_RE: LazyLock<Regex> = LazyLock::new(|| Regex::new(r#"^(?:on|"on"|'on')[ \t]*:"#).unwrap());

/// `onKeyLine`: the 1-based line of the top-level "on:" key.
fn on_key_line(src: &[u8]) -> Option<usize> {
    src.split(|&b| b == b'\n').position(|l| ON_KEY_RE.is_match(l)).map(|i| i + 1)
}

/// `onlyScheduledOrManual`: the workflow is started only by a schedule or by hand. A new commit does not supersede
/// such a run, so there is nothing for a concurrency group to cancel.
fn only_scheduled_or_manual(n: &Workflow) -> bool {
    let on = n.on.as_deref().unwrap_or_default();
    !on.is_empty() && on.iter().all(|e| matches!(e.event_name(), "schedule" | "workflow_dispatch"))
}

impl Pass for RuleConcurrencyLimits {
    fn visit_workflow_pre(&mut self, n: &Workflow) -> VisitResult {
        if is_copilot_setup_steps(&self.path) {
            return Ok(());
        }
        if let Some(c) = &n.concurrency {
            if only_scheduled_or_manual(n) {
                // Nothing supersedes a timer or a manual run, so there is nothing to cancel. Only the option pedantic
                // asks for the choice to be explicit: the bare group form queues runs like cancel-in-progress: false
                // does
                if c.bare && self.base.pedantic(ID) && release_reason(n).is_none() {
                    self.base.report_id(ID, c.pos, "\"concurrency:\" is only a group name. nothing supersedes a run that a schedule or a person starts, so a new run should wait for the running one and not cancel it, which is what the group name does. write the mapping form with \"group:\" and an explicit \"cancel-in-progress: false\", so that the choice is visible");
                }
                return Ok(());
            }
            // Whether runs are cancelled is a choice: serializing a release pipeline is as valid as cancelling the
            // superseded runs of a test pipeline. Only the form which cannot cancel at all is reported.
            if c.bare && !only_workflow_call(n) && release_reason(n).is_none() {
                self.base.report_id(ID, c.pos, "\"concurrency:\" is only a group name, so it cannot cancel superseded runs. use the mapping form with \"group:\" and \"cancel-in-progress: true\"");
            }
            return Ok(());
        }
        if only_workflow_call(n) {
            // The caller decides how many runs of a reusable workflow exist
            return Ok(());
        }
        let scheduled = only_scheduled_or_manual(n);
        if scheduled && !self.base.pedantic(ID) {
            // Nothing supersedes a run of a timer or of a person who started it by hand. With the option pedantic the
            // workflow is reported anyway, for runs that overlap, with advice that does not cancel anything
            return Ok(());
        }
        // Every job needs a limit, at the workflow or on the job itself. That includes the jobs which call a reusable
        // workflow: a concurrency group in the called workflow can deadlock with the one of the caller, so the caller
        // is where the limit belongs (zizmor#1619). A caller that only delegates to reusable workflows which declare
        // a top-level "concurrency:" of their own needs none: the called workflow limits its runs already.
        let jobs: Vec<_> = n.jobs.iter().flat_map(|m| m.values()).collect();
        if jobs.is_empty() || jobs.iter().all(|j| j.concurrency.is_some() || self.callee_limits(j)) {
            return Ok(());
        }

        let line = on_key_line(&self.src).or_else(|| first_key_line(&self.src)).unwrap_or(1);
        let pos = Pos::new(line, 1);
        let mut msg = "workflow has no \"concurrency:\", so every run of it executes at the same time even when a newer run supersedes the older ones. add a top-level \"concurrency:\" with a \"group:\" and \"cancel-in-progress: true\"".to_string();
        if let Some(why) = release_reason(n) {
            // Cancelling a release or a deployment that is running leaves it half done (concurrency-cancels-release),
            // so the group is there to make a new run wait for the running one
            msg = format!(
                "workflow has no \"concurrency:\", so every run of it executes at the same time even when a newer run is started while one is running ({why}). add a top-level \"concurrency:\" with a \"group:\" and \"cancel-in-progress: false\", so that a new run waits for the running release or deployment to finish instead of cancelling it. a newer run that is waiting replaces an older one that is waiting, so add \"queue: max\" when no release may be skipped"
            );
        } else if scheduled {
            msg = scheduled_message(n, &self.path);
        } else if started_by_pull_request(n) {
            msg += &format!(
                ". use a group per pull request such as \"{}\", so that a new push cancels only the older runs of the same pull request and not the runs of the others",
                unused_group(n, caller_aware_group(n, &self.path))
            );
        } else if calls_reusable_workflow(n) {
            msg += &format!(". use a group such as \"{}\"", unused_group(n, caller_aware_group(n, &self.path)));
        }
        if calls_reusable_workflow(n) {
            msg += ". the workflow has jobs that call reusable workflows, and inside a called workflow \"github.workflow\" is the name of the caller, so a group that the caller and the called workflow both build from \"${{ github.workflow }}\" is the same one and the called workflow is cancelled at once. give the group of the caller its own part, such as \"-caller\", so that it never equals the group of a called workflow";
        }
        let (fix, why) = fix_concurrency_limits(n);
        self.base.report_with_fix(ID, pos, msg, fix);
        if let Some(why) = why {
            self.base.no_fix_last(why);
        }
        Ok(())
    }
}

impl Rule for RuleConcurrencyLimits {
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
    action: ActionScope::NotApplicable,
    action_except: &[],
    new: |env| {
        if !config_rule_enabled(env.config.as_deref(), ID) {
            return Vec::new();
        }
        let mut r = RuleConcurrencyLimits::new(env.path, env.src);
        r.local_workflows = Some(env.local_reusable_workflows.clone());
        r.online = env.online.clone();
        vec![Box::new(r)]
    },
};

#[cfg(test)]
mod tests;
