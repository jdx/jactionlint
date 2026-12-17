//! The port of rule_untrusted_artifact.go: `workflow_run` workflows that use an artifact of the triggering run
//! without validating it.

use jactionlint_core::gofmt::{go_equal_fold, go_quote, go_to_lower};
use jactionlint_expr::{ExprNode, LogicalOpKind, visit_expr_node};
use jactionlint_shell::runscript::Command;
use jactionlint_workflow::ast::{Defaults, Exec, Job, Pos, Step, Str, Workflow, contains_expression};
use jactionlint_workflow::uses::{UsesKind, UsesRef};

use super::untrusted::checks::Checks;
use super::untrusted::code::{
    DirWalk, ScriptDir, command_runs_code, command_touches, default_workdir, find_runs_code_from,
    inline_runs_code_from, normalize_dir, step_workdir, under_dir, word_is_under_from,
};
use super::untrusted::conditions::{
    background_done_before, condition_is_guard, flatten_steps_group, go_space, runs_in_background,
};
use super::untrusted::siblings::SiblingWorkflows;
use super::untrusted::{rule_enabled, upstream_workflows_trusted};
use crate::pass::{Pass, VisitResult};
use crate::rule::{ActionScope, Rule, RuleBase, RuleFactory};
use crate::support::environment_gate::{EnvironmentGates, no_gate};
use crate::support::helpers::refs_read;
use crate::support::posture::action_input;
use crate::support::refs::{calls_status_function, collect_expr_refs, condition_exprs, expr_refs, webhook_events};
use crate::support::run_context::analyze_run;

/// `RuleUntrustedArtifact`: `workflow_run` workflows that download an artifact of the run that triggered them and
/// then run it, extract it or put its content in the environment of later steps without checking it. The workflow
/// that made the artifact runs the code of a pull request, so the artifact is whatever the author of the pull request
/// wanted it to be.
pub struct RuleUntrustedArtifact {
    base: RuleBase,
    siblings: SiblingWorkflows,
    active: bool,
    /// Whether the environment of a job holds it back, with the online checks (see `EnvironmentGates`).
    gates: Option<EnvironmentGates>,
    /// The `defaults` of the workflow, for the working directory of the run steps (see [`default_workdir`]).
    wf_defaults: Option<Defaults>,
}

/// `artifactDownload`: a step that downloads artifacts of another run.
struct ArtifactDownload {
    pos: Pos,
    /// The paths in the workspace that the artifact is put in: the directory or the name of the artifact. They are
    /// what later commands are linked to the artifact by. It is empty when the artifact lands in the root of the
    /// workspace under unknown names.
    prefixes: Vec<String>,
    /// The files of the artifact land in the root of the workspace (or where `gh` runs), next to the files there and
    /// over them: a download of one artifact by name without a directory. Any command that runs or reads files of the
    /// workspace may then run or read the artifact. v2 takes the name of the artifact for its directory.
    root: bool,
    /// The artifact comes as an archive that the download did not extract.
    raw: bool,
    /// The offset in the run script of the step right after the command that downloads, for the commands after it in
    /// the same script. `None` for an action.
    end: Option<usize>,
}

impl RuleUntrustedArtifact {
    /// `NewRuleUntrustedArtifact`: the root of the project can be `None`.
    pub fn new(project_root: Option<&str>) -> RuleUntrustedArtifact {
        RuleUntrustedArtifact {
            base: RuleBase::new(
                "untrusted-artifact",
                "Checks that artifacts of the triggering run are validated before they are used",
            ),
            siblings: SiblingWorkflows::new(project_root),
            active: false,
            gates: None,
            wf_defaults: None,
        }
    }
}

impl Pass for RuleUntrustedArtifact {
    fn visit_workflow_pre(&mut self, n: &Workflow) -> VisitResult {
        self.active = false;
        self.wf_defaults = n.defaults.clone();
        if !rule_enabled(self.base.config(), "untrusted-artifact") {
            return Ok(());
        }
        for e in webhook_events(n, &["workflow_run"]) {
            if !upstream_workflows_trusted(&self.siblings, e) {
                self.active = true;
            }
        }
        Ok(())
    }

    fn visit_job_pre(&mut self, n: &Job) -> VisitResult {
        if !self.active || condition_is_guard(n.if_.as_ref()) {
            return Ok(());
        }
        // The reviewers of an environment decide, unless the online checks find that there are none
        let env_job = n.environment.as_ref().is_some_and(|e| e.name.is_some());
        if env_job && self.gates.is_none() {
            return Ok(());
        }
        let default_wd = default_workdir(self.wf_defaults.as_ref(), n);
        let default_shell = default_shell(self.wf_defaults.as_ref(), n);
        let (steps, groups) = flatten_steps_group(n.steps.as_deref().unwrap_or_default());
        // the checks of each step, once a step downloads
        let mut fates: Option<Vec<Checks>> = None;
        for (i, s) in steps.iter().copied().enumerate() {
            if condition_is_guard(s.if_.as_ref()) {
                continue;
            }
            let Some(dl) = download_of(s) else { continue };
            if self.base.pedantic("untrusted-artifact") && is_blanket_download(s) {
                // The reviewers of the environment decide here too, unless the online checks find that there are none
                let (mut note, mut held) = (String::new(), false);
                if env_job {
                    match no_gate(self.gates.as_ref(), n) {
                        Some(n) => note = format!(". {n}"),
                        None => held = true,
                    }
                }
                if !held {
                    self.base.report_id(
                        "untrusted-artifact",
                        dl.pos,
                        format!(
                            "this step downloads every artifact of the run that triggered the workflow, which ran the code of a pull request, not only the one it expects{note}. name it with \"name:\" (or select a few with \"pattern:\") so that nothing else of what the pull request uploaded reaches the workspace"
                        ),
                    );
                }
            }
            let fates = fates.get_or_insert_with(|| {
                steps.iter().map(|s| Checks::of(s, default_shell.as_deref())).collect::<Vec<_>>()
            });
            // A download step that validates after the download is a check for the steps after it, like a later step
            // that validates; a check before the download looked at what was there before
            let after = dl.end.unwrap_or(0);
            let mut checks = if fates[i].starts().any(|o| o >= after) { vec![i] } else { Vec::new() };
            // the commands of the download step after the download that no check of it before them holds back
            let mut used = dl.end.and_then(|end| {
                artifact_use(s, &dl, &default_wd, end, &|off, output| fates[i].blocks(end, off, output))
                    .map(|how| (s, how))
            });
            // a checkout cleaned the workspace, if it did not fail first
            let mut cleaned = false;
            for (j, later) in steps.iter().copied().enumerate().skip(i + 1) {
                if used.is_some() {
                    break;
                }
                if cleaned && !later.if_.as_ref().is_some_and(runs_after_failure) {
                    continue; // it runs only after the checkout succeeded
                }
                // the files of the artifact are gone, unless a download in the background may still put them back
                if dl.root && groups[j] == 0 && background_done_before(&steps, &groups, i, j) && cleans_workspace(later)
                {
                    cleaned = true;
                    continue;
                }
                // the steps from here on may rely on a check that runs before them and stops the job when it fails.
                // The steps of a parallel group run together: a check in a group does not hold back the steps beside
                // it, only the ones after the group. A check that runs in the background holds back only the steps
                // after a wait for it
                let held = checks.iter().any(|&c| {
                    (groups[c] == 0 || groups[c] != groups[j])
                        && background_done_before(&steps, &groups, c, j)
                        && check_holds(steps[c], fates[c].stops_step(if c == i { after } else { 0 }), s, later)
                });
                // a check beside the download in a parallel group, or while a download in the background goes on, may
                // finish before the artifact is there and cannot vouch for it
                if fates[j].starts().next().is_some()
                    && (groups[i] == 0 || groups[j] != groups[i])
                    && background_done_before(&steps, &groups, i, j)
                {
                    checks.push(j);
                }
                if held || condition_is_guard(later.if_.as_ref()) {
                    continue; // a step a maintainer has to allow does not use the artifact on its own
                }
                // a step that validates may use the artifact where none of its checks holds the use back
                used = artifact_use(later, &dl, &default_wd, 0, &|off, output| fates[j].blocks(0, off, output))
                    .map(|how| (later, how));
            }
            let Some((at, how)) = used else { continue };
            let mut gate = String::new();
            if env_job {
                let Some(note) = no_gate(self.gates.as_ref(), n) else {
                    return Ok(()); // the reviewers of the environment decide
                };
                gate = format!(". {note}");
            }
            self.base.report_id(
                "untrusted-artifact",
                dl.pos,
                format!(
                    "this step downloads an artifact of the run that triggered the workflow, which ran the code of a pull request, and the step at line {} {how} without validating its content first. the artifact is whatever the pull request wanted, and this workflow has a write token and secrets{gate}. match the content against a strict pattern (for example digits only) before you use it, and never run or extract it",
                    at.pos.line
                ),
            );
        }
        Ok(())
    }
}

/// The step `check`, which validates data, protects the later step `used` from the artifact of the download step `dl`:
/// it runs whenever `used` runs, and its failure stops the job before `used`. It runs when it has no condition, only
/// the implicit one (`success()`, `always()`, `!cancelled()`), or the condition of the download or of `used` when that
/// condition is sure to have the same value at both steps (see [`same_condition`]); it stops the job when it fails
/// unless `continue-on-error` is set or its script swallows the failure of its checks (`stops`, see
/// [`Checks::stops_step`]); and `used` is skipped after a failure (see [`runs_after_failure`]). The caller also
/// requires that a check that runs in the background is waited for before `used` (see [`background_done_before`]).
/// v2 takes any step that validates for a check.
fn check_holds(check: &Step, stops: bool, dl: &Step, used: &Step) -> bool {
    if check.continue_on_error.as_ref().is_some_and(|c| c.expression.is_some() || c.value) {
        return false;
    }
    if !stops {
        return false;
    }
    if used.if_.as_ref().is_some_and(runs_after_failure) {
        return false;
    }
    let Some(cond) = &check.if_ else { return true };
    let Some(c) = single_condition(cond) else { return false };
    let implicit = match &c {
        ExprNode::FuncCall { callee, args, .. } => {
            args.is_empty() && (go_equal_fold(callee, "success") || go_equal_fold(callee, "always"))
        }
        ExprNode::NotOp { operand, .. } => {
            matches!(operand.as_ref(), ExprNode::FuncCall { callee, args, .. } if args.is_empty() && go_equal_fold(callee, "cancelled"))
        }
        _ => false,
    };
    implicit || [dl, used].iter().any(|s| s.if_.as_ref().is_some_and(|i| same_condition(&c, i)))
}

/// The shell of `defaults.run` of the job, or else of the workflow, for the run steps without `shell:`.
fn default_shell(wf: Option<&Defaults>, j: &Job) -> Option<String> {
    fn of(d: Option<&Defaults>) -> Option<&Str> {
        d?.run.as_ref()?.shell.as_ref()
    }
    of(j.defaults.as_ref()).or_else(|| of(wf)).map(|s| s.value.clone())
}

/// The expression of a condition that is one expression: written without `${{ }}`, or as one `${{ }}` and nothing
/// else. `None` for any other condition, or one that cannot be parsed.
fn single_condition(cond: &Str) -> Option<ExprNode> {
    if cond.contains_expression() && !cond.is_expression_assigned() {
        return None;
    }
    let (mut exprs, ok) = condition_exprs(Some(cond));
    if !ok || exprs.len() != 1 {
        return None;
    }
    exprs.pop()
}

/// The condition `other` of another step is the expression `c`, and has the same value at both steps. The expressions
/// are compared as syntax trees, so white space and quoting outside string literals do not matter, but the content of
/// a string literal does (`'dry run'` is not `'dryrun'`). The value is the same only when the condition reads nothing
/// that may change between the steps (see [`reads_only_job_constants`]).
fn same_condition(c: &ExprNode, other: &Str) -> bool {
    single_condition(other).is_some_and(|o| same_expr(c, &o)) && reads_only_job_constants(c)
}

/// The two expressions are the same syntax tree. Names of contexts, properties and functions are compared without
/// case, as GitHub does; literals by their value.
fn same_expr(a: &ExprNode, b: &ExprNode) -> bool {
    use ExprNode as E;
    match (a, b) {
        (E::Variable { name: x, .. }, E::Variable { name: y, .. }) => go_equal_fold(x, y),
        (E::Null { .. }, E::Null { .. }) => true,
        (E::Bool { value: x, .. }, E::Bool { value: y, .. }) => x == y,
        (E::Int { value: x, .. }, E::Int { value: y, .. }) => x == y,
        (E::Float { value: x, .. }, E::Float { value: y, .. }) => x == y,
        (E::String { value: x, .. }, E::String { value: y, .. }) => x == y,
        (E::ObjectDeref { receiver: r1, property: p1 }, E::ObjectDeref { receiver: r2, property: p2 }) => {
            go_equal_fold(p1, p2) && same_expr(r1, r2)
        }
        (E::ArrayDeref { receiver: r1 }, E::ArrayDeref { receiver: r2 }) => same_expr(r1, r2),
        (E::IndexAccess { operand: o1, index: i1 }, E::IndexAccess { operand: o2, index: i2 }) => {
            same_expr(o1, o2) && same_expr(i1, i2)
        }
        (E::NotOp { operand: x, .. }, E::NotOp { operand: y, .. }) => same_expr(x, y),
        (E::CompareOp { kind: k1, left: l1, right: r1 }, E::CompareOp { kind: k2, left: l2, right: r2 }) => {
            k1 == k2 && same_expr(l1, l2) && same_expr(r1, r2)
        }
        (E::LogicalOp { kind: k1, left: l1, right: r1 }, E::LogicalOp { kind: k2, left: l2, right: r2 }) => {
            k1 == k2 && same_expr(l1, l2) && same_expr(r1, r2)
        }
        (E::FuncCall { callee: c1, args: a1, .. }, E::FuncCall { callee: c2, args: a2, .. }) => {
            go_equal_fold(c1, c2) && a1.len() == a2.len() && a1.iter().zip(a2).all(|(x, y)| same_expr(x, y))
        }
        _ => false,
    }
}

/// The properties of the `github` context that stay the same for the whole job. The others belong to the step: the
/// runner sets `github.action*` for the action it runs, and creates new files for each step and stores their paths in
/// `github.env`, `github.path`, `github.output`, `github.state` and `github.step_summary`. The feature-flagged
/// `github.artifacts*` and any property GitHub adds later are left out, as they may too.
const JOB_GITHUB_PROPS: &[&str] = &[
    "actor",
    "actor_id",
    "api_url",
    "artifact_cache_size_limit",
    "base_ref",
    "event",
    "event_name",
    "event_path",
    "graphql_url",
    "head_ref",
    "job",
    "job_workflow_sha",
    "ref",
    "ref_name",
    "ref_protected",
    "ref_type",
    "repository",
    "repository_id",
    "repository_owner",
    "repository_owner_id",
    "repository_visibility",
    "repositoryurl",
    "retention_days",
    "run_attempt",
    "run_id",
    "run_number",
    "secret_source",
    "server_url",
    "sha",
    "token",
    "triggering_actor",
    "workflow",
    "workflow_ref",
    "workflow_sha",
    "workspace",
];

/// The expression reads only values that stay the same for the whole job, so it has the same value at every step of
/// it: the contexts `matrix`, `strategy`, `needs`, `inputs`, `vars`, `secrets` and `runner`, the properties of
/// `github` in [`JOB_GITHUB_PROPS`], and the functions that only compute on their arguments. `env` and `steps` change from step to step (the `env:` of a step, a write to
/// `$GITHUB_ENV`, the outputs and outcome of an earlier step), so does `job` (`job.status`), and `hashFiles()` reads
/// the workspace, which the steps change. Status functions are left to [`runs_after_failure`]: a failure does not go
/// away, so `failure()` and `cancelled()` stay true once they are, and the use, which is skipped after a failure, runs
/// only where `success()` was true at the check. Anything else may differ.
fn reads_only_job_constants(e: &ExprNode) -> bool {
    let mut refs = Vec::new();
    collect_expr_refs(e, None, &mut refs);
    let refs_ok = refs.iter().all(|r| match r.chain.first().map(String::as_str) {
        Some("matrix" | "strategy" | "needs" | "inputs" | "vars" | "secrets" | "runner") => true,
        Some("github") => r.chain.get(1).is_some_and(|p| JOB_GITHUB_PROPS.contains(&p.as_str())),
        _ => false,
    });
    let mut funcs_ok = true;
    visit_expr_node(e, |n, _, entering| {
        if let ExprNode::FuncCall { callee, .. } = n
            && entering
            && ![
                "contains",
                "startswith",
                "endswith",
                "format",
                "join",
                "tojson",
                "fromjson",
                "success",
                "always",
                "failure",
                "cancelled",
            ]
            .iter()
            .any(|f| go_equal_fold(callee, f))
        {
            funcs_ok = false;
        }
    });
    refs_ok && funcs_ok
}

/// The condition of a step may let it run after an earlier step failed. Without a status function GitHub adds
/// `success()` to it, so the step is skipped. With one, the step is skipped only when the condition is a single
/// expression that requires a bare `success()`: the whole expression or one operand of its top-level `&&`. Any other
/// call of a status function may be true after the failure: `always()`, `failure()`, `cancelled()`, and `success()`
/// that is negated, compared or one side of `||` (`!success()`, `success() == false`, `success() || x`). A condition
/// that cannot be parsed may run too.
fn runs_after_failure(cond: &Str) -> bool {
    let (exprs, ok) = condition_exprs(Some(cond));
    if !ok {
        return true; // unknown
    }
    if !calls_status_function(&exprs, true) {
        return false;
    }
    if exprs.len() != 1 || (cond.contains_expression() && !cond.is_expression_assigned()) {
        return true;
    }
    !requires_success(&exprs[0])
}

/// The expression is false whenever `success()` is: it is `success()` or a `&&` with such an operand.
fn requires_success(e: &ExprNode) -> bool {
    match e {
        ExprNode::FuncCall { callee, args, .. } => args.is_empty() && go_equal_fold(callee, "success"),
        ExprNode::LogicalOp { kind: LogicalOpKind::And, left, right } => {
            requires_success(left) || requires_success(right)
        }
        _ => false,
    }
}

/// `downloadOf`: the download of artifacts from another run that the step makes.
fn download_of(s: &Step) -> Option<ArtifactDownload> {
    match &s.exec {
        Some(Exec::Action(e)) => {
            let uses = e.uses.as_ref()?;
            if uses.contains_expression() {
                return None;
            }
            let u = UsesRef::parse(&uses.value);
            if u.kind != UsesKind::Action {
                return None;
            }
            let mut dl = ArtifactDownload { pos: uses.pos, prefixes: Vec::new(), root: false, raw: false, end: None };
            let name = go_to_lower(&u.canonical_name());
            match name.as_str() {
                "actions/download-artifact" => {
                    // without "run-id", the artifacts of the current run
                    let input = e.inputs.as_ref()?.get("run-id")?;
                    let (refs, _) = expr_refs(&input.value);
                    if !refs_read(&refs, &["github", "event", "workflow_run"]) {
                        return None;
                    }
                }
                // the same "name" and "path" inputs (blablacar's takes the last artifact of that name of any run,
                // branch or workflow, so the one of a pull request too)
                "dawidd6/action-download-artifact"
                | "aochmann/actions-download-artifact"
                | "blablacar/action-download-last-artifact" => {}
                "bettermarks/action-artifact-download" => {
                    // no "path": the artifact is put in the workspace under "rename" or, without it, "artifact_name".
                    // A "rename" which is set decides where the files land; one that cannot be read (an expression,
                    // the root) leaves the place unknown, and "artifact_name" is not it.
                    let name = if action_input(e, "rename").is_some_and(|v| !v.is_empty()) {
                        "rename"
                    } else {
                        "artifact_name"
                    };
                    if let Some(v) = action_input(e, name)
                        && !v.is_empty()
                        && !contains_expression(v)
                        && !normalize_dir(v).is_empty()
                    {
                        dl.prefixes.push(normalize_dir(v));
                    }
                    return Some(dl);
                }
                "actions/github-script" => {
                    let script = action_input(e, "script")?;
                    if !script.contains("listWorkflowRunArtifacts") || !script.contains("downloadArtifact") {
                        return None;
                    }
                    dl.raw = true;
                    return Some(dl);
                }
                _ => return None,
            }
            if let Some(p) = action_input(e, "path")
                && !normalize_dir(p).is_empty()
            {
                dl.prefixes.push(normalize_dir(p));
            } else if action_input(e, "name").is_some_and(|n| !n.is_empty())
                && !action_input(e, "name_is_regexp").is_some_and(|v| !go_equal_fold(v, "false"))
            {
                // one artifact by name is extracted into the path, the root of the workspace by default, and not into
                // a directory of its name (download-artifact since v2, dawidd6's unless the name is a regular
                // expression, aochmann's, blablacar's); several artifacts each go to a directory of their name
                dl.root = true;
            } else if name == "actions/download-artifact"
                && action_input(e, "merge-multiple").is_some_and(|v| contains_expression(v) || go_equal_fold(v, "true"))
            {
                // with merge-multiple (v4), the artifacts are all extracted into the path itself
                dl.root = true;
            }
            Some(dl)
        }
        Some(Exec::Run(e)) => {
            let analyzed = analyze_run(Some(e))?;
            for c in &analyzed.script.commands {
                if c.name != "gh" || c.verb() != "run" || c.sub(1) != "download" {
                    continue;
                }
                let pos = e.run_pos.unwrap_or(s.pos);
                // `gh run download` without a run ID, or with the ID of the current run, does not fetch what the
                // triggering run uploaded
                if !downloads_other_run(c) {
                    continue;
                }
                let mut dl =
                    ArtifactDownload { pos, prefixes: Vec::new(), root: false, raw: false, end: Some(c.loc.end) };
                for w in c.flag_values(&["-D", "--dir"]) {
                    let d = normalize_dir(&w.value);
                    if !d.is_empty() {
                        dl.prefixes.push(d);
                    }
                }
                if dl.prefixes.is_empty() {
                    let names = c.flag_values(&["-n", "--name"]);
                    if names.len() == 1 && !c.has_flag(&["-p", "--pattern"]) {
                        // one artifact by name is extracted into the directory, the current one by default; several
                        // each go to a directory of their name
                        dl.root = true;
                    } else {
                        for w in names {
                            if !w.dynamic() {
                                dl.prefixes.push(w.value.clone());
                            }
                        }
                    }
                }
                return Some(dl);
            }
            None
        }
        _ => None,
    }
}

/// The step surely checks out the repository at the root of the workspace and cleans it, which removes the files
/// that a download put there: `actions/checkout` without `path` (or with the root), without `clean: false`, without
/// `if:` and not in the background. In a directory that is not a repository, it deletes what is there; in one, it
/// runs `git clean -ffdx` and `git reset --hard`. It may fail before that (reading its inputs, finding git), so with
/// `continue-on-error` the next steps may find the files, and a later step that runs after a failure (see
/// [`runs_after_failure`]) may too.
fn cleans_workspace(s: &Step) -> bool {
    let Some(Exec::Action(e)) = &s.exec else { return false };
    let Some(uses) = &e.uses else { return false };
    if s.if_.is_some()
        || runs_in_background(s)
        || s.continue_on_error.as_ref().is_some_and(|c| c.expression.is_some() || c.value)
        || uses.contains_expression()
        || e.inputs_unknown()
    {
        return false;
    }
    let u = UsesRef::parse(&uses.value);
    u.kind == UsesKind::Action
        && go_equal_fold(&u.canonical_name(), "actions/checkout")
        && action_input(e, "path").is_none_or(|p| normalize_dir(p).is_empty())
        && action_input(e, "clean").is_none_or(|v| go_equal_fold(v, "true"))
}

/// `isBlanketDownload`: the step downloads artifacts of another run without saying which: no name and no pattern,
/// so it fetches all of them.
fn is_blanket_download(s: &Step) -> bool {
    match &s.exec {
        Some(Exec::Action(e)) => {
            let Some(uses) = &e.uses else { return false };
            if e.inputs_unknown() {
                return false;
            }
            let has = |names: &[&str]| {
                names.iter().any(|n| action_input(e, n).is_some_and(|v| !v.trim_matches(go_space).is_empty()))
            };
            match go_to_lower(&UsesRef::parse(&uses.value).canonical_name()).as_str() {
                "actions/download-artifact" => !has(&["name", "pattern", "artifact-ids"]),
                "dawidd6/action-download-artifact" | "aochmann/actions-download-artifact" => !has(&["name"]),
                _ => false,
            }
        }
        Some(Exec::Run(e)) => {
            let Some(analyzed) = analyze_run(Some(e)) else { return false };
            for c in &analyzed.script.commands {
                if c.name == "gh" && c.verb() == "run" && c.sub(1) == "download" && downloads_other_run(c) {
                    return !c.has_flag(&["-n", "--name", "-p", "--pattern"]);
                }
            }
            false
        }
        _ => false,
    }
}

/// `downloadsOtherRun`: `gh run download` names a run other than the current one: its run ID is the first word
/// after "download" (the other words are flags and their values).
fn downloads_other_run(c: &Command) -> bool {
    let Some(id) = c.positional.get(2) else { return false };
    let raw = go_to_lower(&id.raw);
    !(raw.contains("github.run_id") || raw.contains("github_run_id"))
}

/// `artifactUse`: the step runs or extracts something from the artifact, or writes its content to the environment
/// of later steps, and how.
/// Only the commands of a run script that start at `from` or after it (offsets in the script), and that a check
/// does not hold back (`blocked`, which is also asked whether a check filters the output written at an offset),
/// count.
fn artifact_use(
    s: &Step,
    dl: &ArtifactDownload,
    default_wd: &str,
    from: usize,
    blocked: &dyn Fn(usize, bool) -> bool,
) -> Option<String> {
    let counts = |off: usize| off >= from && !blocked(off, false);
    let output_counts = |off: usize| off >= from && !blocked(off, true);
    let e = match &s.exec {
        Some(Exec::Action(a)) => {
            // an action below the download directory is code of the artifact
            let uses = a.uses.as_ref()?;
            if uses.contains_expression() || UsesRef::parse(&uses.value).kind != UsesKind::Local {
                return None;
            }
            let v = normalize_dir(&uses.value);
            if dl.root || dl.prefixes.iter().any(|p| under_dir(&v, p)) {
                return Some(format!("runs the local action {}", uses.value));
            }
            return None;
        }
        Some(Exec::Run(e)) => e,
        _ => return None,
    };
    e.run.as_ref()?;
    let analyzed = analyze_run(Some(e))?;
    let script = &analyzed.script;
    let under = |c: &Command, cwd: &ScriptDir| dl.prefixes.iter().any(|p| command_touches(c, p, cwd));
    let wd = step_workdir(s, default_wd);
    // find runs what it finds below where it looks, so it need not name the directory, and an inline program names it
    // in the commands it starts
    let runs_from = |c: &Command, cwd: &ScriptDir| {
        if c.name == "find" {
            dl.prefixes.iter().any(|p| find_runs_code_from(c, p, cwd))
        } else {
            under(c, cwd) || dl.prefixes.iter().any(|p| inline_runs_code_from(c, p, cwd))
        }
    };
    let mut walk = DirWalk::new(dl.prefixes.iter().map(String::as_str).collect(), &wd);
    // where each command of the script may run, and whether it may run in the directory, for the writes to the
    // environment
    let mut at: Vec<(bool, ScriptDir)> = Vec::with_capacity(script.commands.len());
    for (i, c) in script.commands.iter().enumerate() {
        walk.follow(script, i);
        // in the directory of the download, or anywhere in the workspace when the artifact is in its root
        let here = walk.in_dir() || (dl.root && !walk.cwd.dirs().is_empty());
        at.push((here, walk.cwd.clone()));
        if c.name == "cd" || c.name == "pushd" || !counts(c.loc.offset) {
            continue;
        }
        if is_extraction(c) && (dl.raw || under(c, &walk.cwd) || here) {
            return Some(format!("extracts it with {}", go_quote(&c.name)));
        }
        if command_runs_code(c) && (here || runs_from(c, &walk.cwd)) {
            return Some(format!("runs it with {}", go_quote(&c.name)));
        }
    }
    // a command reads the artifact: it names it, or reads a relative file where it may run in the directory
    let reads = |k: usize| {
        let (here, cwd) = &at[k];
        let c = &script.commands[k];
        under(c, cwd) || (*here && reads_relative_file(c))
    };
    for w in script.writes_to(&["GITHUB_ENV", "GITHUB_PATH", "GITHUB_OUTPUT"]) {
        // a write that a check holds back, or the output of a pipeline that a check in an earlier stage filters
        // (`grep -E ... f | head -n 1 >> "$GITHUB_ENV"`); but a later stage of that pipeline runs beside the check
        // whatever its outcome, so what it reads on its own is not filtered (`grep -qE ... f | cat f >> ...`, `cat
        // < f`), unlike what it reads from the pipe
        let held = !output_counts(w.redirect.loc.offset);
        let writes = || Some(format!("writes its content to ${}", w.var));
        let own: Vec<usize> = w
            .producers
            .iter()
            .copied()
            .filter(|&p| {
                let off = script.commands[p].loc.offset;
                off >= from && (!held || (counts(off) && !output_counts(off)))
            })
            .collect();
        for &p in &own {
            if reads(p) || script.commands[p].words.iter().any(|word| word.subs.iter().any(|&sub| reads(sub))) {
                return writes();
            }
        }
        // read VAR < file; echo "VAR=$VAR" >> $GITHUB_ENV. The places of a redirect are those of its command, or of
        // the commands of its group; one attached to neither may be anywhere in the script. A held write takes only
        // the redirects of the stages that read on their own
        for r in &script.redirects {
            if r.op != "<" || !counts(r.loc.offset) {
                continue;
            }
            let Some(t) = &r.target else { continue };
            let cmds: Vec<usize> = r.cmd.into_iter().chain(r.inner.iter().copied()).collect();
            if held && !cmds.iter().any(|k| own.contains(k)) {
                continue;
            }
            let places: Vec<&(bool, ScriptDir)> =
                if cmds.is_empty() { at.iter().collect() } else { cmds.iter().map(|&k| &at[k]).collect() };
            let relative = !t.value.starts_with('/') && !t.value.starts_with('~') && !t.dynamic();
            if places
                .iter()
                .any(|(here, cwd)| (*here && relative) || dl.prefixes.iter().any(|p| word_is_under_from(t, p, cwd)))
            {
                return writes();
            }
        }
    }
    None
}

/// `readsRelativeFile`: the command is one that reads a file named by a relative path, which in the download
/// directory is a file of the artifact.
fn reads_relative_file(c: &Command) -> bool {
    if !matches!(
        c.name.as_str(),
        "cat"
            | "head"
            | "tail"
            | "jq"
            | "yq"
            | "grep"
            | "egrep"
            | "fgrep"
            | "sed"
            | "awk"
            | "cut"
            | "tr"
            | "sort"
            | "uniq"
            | "wc"
            | "xargs"
            | "tac"
            | "rev"
            | "nl"
    ) {
        return false;
    }
    c.positional.iter().any(|w| {
        let v = &w.value;
        !v.is_empty() && !v.starts_with('/') && !v.starts_with('~') && !v.starts_with('-')
    })
}

/// `isExtraction`: the command unpacks an archive.
fn is_extraction(c: &Command) -> bool {
    match c.name.as_str() {
        "unzip" | "bsdtar" | "ditto" | "gunzip" | "7z" | "7za" | "7zr" | "unrar" => {
            c.name != "7z" || c.verb() == "x" || c.verb() == "e"
        }
        "tar" => c.has_flag(&["-x", "--extract", "--get"]) || (!c.verb().is_empty() && c.verb().starts_with('x')),
        _ => false,
    }
}

impl Rule for RuleUntrustedArtifact {
    fn base(&self) -> &RuleBase {
        &self.base
    }
    fn base_mut(&mut self) -> &mut RuleBase {
        &mut self.base
    }
}

/// The factory of the rule, which `rule::PORTED` lists.
pub static FACTORY: RuleFactory = RuleFactory {
    name: "untrusted-artifact",
    ids: &["untrusted-artifact"],
    action: ActionScope::CallerDependent,
    action_except: &[],
    new: |env| {
        let mut r = RuleUntrustedArtifact::new(env.project_root);
        r.gates = EnvironmentGates::new(env, env.rule_debug());
        vec![Box::new(r)]
    },
};

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_condition_runs_after_failure() {
        let runs = |c: &str| runs_after_failure(&Str { value: c.to_string(), ..Str::default() });
        for c in [
            "github.ref == 'refs/heads/main'",
            "success()",
            "${{ success() }}",
            "Success() && github.ref == 'refs/heads/main'",
            "github.ref == 'refs/heads/main' && (success() && always())",
        ] {
            assert!(!runs(c), "{c}");
        }
        for c in [
            "always()",
            "failure()",
            "!cancelled()",
            "!success()",
            "${{ !success() }}",
            "success() == false",
            "false == success()",
            "success() != true",
            "!(success() && github.ref == 'refs/heads/main')",
            "success() || github.ref == 'refs/heads/main'",
            "${{ success() }} && ${{ github.ref == 'refs/heads/main' }}",
            "success(",
        ] {
            assert!(runs(c), "{c}");
        }
    }
}
