//! The port of rule_expression.go and availability_action.go: the syntax and the semantics of the `${{ }}`
//! expressions of a workflow or of the metadata of an action, with their types, the contexts and the special
//! functions which are available where they are, the outputs of the steps, the jobs and the reusable workflows, and the
//! inputs passed to a reusable workflow.
//!
//! The factory "expression" also creates the rule of template injection ([`template_injection::new_rule`]), whose
//! findings are of the same kind.
//!
//! v2 keeps the workflow in the rule between the callbacks; the port keeps what it reads of it (the outputs of the
//! jobs, whether it is a composite action, the outputs of the action and the note about its callers).
//!
//! With --online the outputs of the actions and the inputs and outputs of the reusable workflows of other
//! repositories are read from GitHub (`remoteActionOutputsType`, `remoteWorkflowMetadata`).
//!
//! A template injection finding of a `run:` script gets the fix of its expansion (`attachTemplateInjectionFix`). v2
//! plans it when it reports the finding, with the workflow, the job and the step which it keeps in the rule; the port
//! plans it in `visit_workflow_post`, which has the workflow, for the findings it noted.

use std::collections::BTreeMap;
use std::sync::Arc;

use jactionlint_core::gofmt::{go_parse_float, go_quote};
use jactionlint_data::availability::workflow_key_availability;
use jactionlint_data::popular_actions::popular_action;
use jactionlint_expr::{
    EventPayload, ExprError, ExprNode, ExprSemanticsChecker, ExprType, LogicalOpKind, ObjectType,
    payload_of_webhook_events, visit_expr_node,
};
use jactionlint_github::OnlineSession;
use jactionlint_workflow::ast::{
    ActionFile, Bool, Concurrency, Container, Defaults, Env, Event, Exec, Float, Int, Job, Matrix, MatrixRow, Pos,
    RawYamlValue, Snapshot, Step, Str, WebhookEventFilter, Workflow, WorkflowCall, WorkflowCallEventInputType,
    WorkflowCallEventOutput, WorkflowDispatchEventInputType, go_space, is_expr_assigned,
};
use jactionlint_workflow::comments::CommentIndex;
use jactionlint_workflow::uses::{UsesRef, canon_local_uses_spec};

use crate::pass::{Pass, VisitResult};
use crate::rule::{ActionScope, Rule, RuleBase, RuleEnv, RuleFactory};
use crate::rules::obfuscation;
use crate::rules::template_injection::{self, is_code_exec_input};
use crate::rules::triggers_util::config_or_default;
use crate::support::action_metadata::{ActionMetadata, LocalActionsCache};
use crate::support::exprs::{cond_expr, placeholders};
use crate::support::online::{remote_action, remote_action_lookup, remote_workflow, remote_workflow_lookup};
use crate::support::popular::{known_popular_action, resolve_popular_spec};
use crate::support::reusable_workflow::{LocalReusableWorkflowCache, ReusableWorkflowMetadata};
use crate::support::sites::expr_text_offset;
use crate::support::source::{SourceIndex, value_position};

/// `actionInputDefaultKey`: the key of the default of an input in an action.yml.
const ACTION_INPUT_DEFAULT_KEY: &str = "inputs.<input_id>.default";
/// `actionRunsIfKey`: the key of `runs.pre-if` and `runs.post-if` in an action.yml.
const ACTION_RUNS_IF_KEY: &str = "runs.pre-if";

/// `stepParallelKey`: the workflow key used to look up context availability for the 'background', 'wait', and
/// 'cancel' step fields. The context availability table does not list these new keys yet, so they are treated like
/// their sibling 'continue-on-error' field.
const STEP_PARALLEL_KEY: &str = "jobs.<job_id>.steps.continue-on-error";

/// `actionKeyAvailability` (availability_action.go): the availability of contexts and special functions at the keys
/// of an action.yml (action metadata), which the table generated from the documentation does not have. The values
/// are lower case, like the ones of the generated table.
fn action_key_availability(key: &str) -> Option<(&'static [&'static str], &'static [&'static str])> {
    match key {
        // The default of an input is evaluated by the runner with the definition "input-default-context" of its
        // action_yaml.json, and the language service has the same list. A workflow context such as `env` or
        // `inputs` is not there, so the runner stops with "Unrecognized named-value".
        // https://github.com/actions/runner/blob/main/src/Runner.Worker/action_yaml.json
        // https://github.com/actions/languageservices/blob/main/workflow-parser/src/action-v1.0.json
        ACTION_INPUT_DEFAULT_KEY => Some((&["github", "job", "matrix", "runner", "strategy"], &["hashfiles"])),
        // `pre-if` and `post-if` are stored as a string by the runner and evaluated later with the contexts of the
        // job, so any context of a job can be in them. The language service lists a narrower set, which the runner
        // does not enforce, so only a name which is no context at all is reported (languageservices#317).
        ACTION_RUNS_IF_KEY => Some((
            &["env", "github", "inputs", "job", "matrix", "needs", "runner", "secrets", "steps", "strategy", "vars"],
            &["always", "cancelled", "failure", "hashfiles", "success"],
        )),
        _ => None,
    }
}

/// `typedExpr`: the type of one `${{ }}` of a string and the position of its `${{`.
#[derive(Debug, Clone)]
struct TypedExpr {
    ty: ExprType,
    pos: Pos,
}

/// `exprOrigin`: where the text of the expression which is checked comes from: it starts at the byte offset `base`
/// of the value of the string, and `text` is the rest of the value from there.
#[derive(Clone, Copy)]
struct Origin<'a> {
    s: &'a Str,
    base: usize,
    text: &'a str,
}

/// What the rule reads of a job of the workflow when another job needs it.
struct JobInfo {
    /// The names of the outputs of the job, when it is not a call of a reusable workflow.
    outputs: Vec<String>,
    /// `Some` when the job calls a reusable workflow: its `uses:`.
    call: Option<Option<Str>>,
}

/// `RuleExpression`.
pub struct RuleExpression {
    base: RuleBase,
    matrix_ty: Option<ObjectType>,
    steps_ty: Option<ObjectType>,
    needs_ty: Option<ObjectType>,
    secrets_ty: Option<ObjectType>,
    inputs_ty: Option<ObjectType>,
    dispatch_inputs_ty: Option<ObjectType>,
    jobs_ty: Option<ObjectType>,
    /// What is known of `github.event`, or `None`.
    payload: Option<EventPayload>,
    /// v2's `rule.workflow` is set: the rule is past the checks of the workflow level of `VisitWorkflowPre`.
    in_workflow: bool,
    /// The workflow is a composite action (`IsComposite`).
    composite: bool,
    /// `callerWarning` of the workflow.
    caller_warning: String,
    /// The jobs of the workflow by their IDs.
    jobs: BTreeMap<String, JobInfo>,
    /// The values of the outputs of the action, when the file is an action.yml.
    action_outputs: Option<Vec<Option<Str>>>,
    /// An `if:` condition without `${{ }}` is being checked.
    bare_if: bool,
    local_actions: Arc<LocalActionsCache>,
    local_workflows: Arc<LocalReusableWorkflowCache>,
    src: Option<SourceIndex>,
    /// `online`: reads the outputs of actions which are not in the data set; `None` when the online checks are off.
    online: Option<Arc<OnlineSession>>,
    /// The comments of the workflow being checked (`rule.workflow.Comments`), for the version comments of the steps.
    comments: Option<CommentIndex>,
    /// The string being checked is the `run:` script of a step (v2's `scriptRun` and `scriptStr` are set).
    in_run_script: bool,
    /// The template injection findings of the `run:` scripts which get the fix of their expansion
    /// (`attachTemplateInjectionFix`). v2 plans the fix when it reports the finding, with the workflow, the job and
    /// the step it keeps in the rule; the port plans it in `visit_workflow_post`, which has the workflow.
    ti_fixes: Vec<TiFixSite>,
}

/// A template injection finding of a `run:` script, which waits for the fix of the expansion.
struct TiFixSite {
    /// The address of the script ([`Str`]) in the syntax tree, which identifies it while the workflow is visited.
    script: usize,
    /// The index of the finding in the findings of the rule.
    err: usize,
    /// The byte offset of the `${{` of the expansion in the value of the script.
    start: usize,
}

impl RuleExpression {
    /// `NewRuleExpression`.
    pub fn new(
        actions: Arc<LocalActionsCache>,
        workflows: Arc<LocalReusableWorkflowCache>,
        src: Option<&[u8]>,
    ) -> RuleExpression {
        RuleExpression {
            base: RuleBase::new(
                "expression",
                "Syntax and semantics checks for expressions embedded with ${{ }} syntax",
            ),
            matrix_ty: None,
            steps_ty: None,
            needs_ty: None,
            secrets_ty: None,
            inputs_ty: None,
            dispatch_inputs_ty: None,
            jobs_ty: None,
            payload: None,
            in_workflow: false,
            composite: false,
            caller_warning: String::new(),
            jobs: BTreeMap::new(),
            action_outputs: None,
            bare_if: false,
            local_actions: actions,
            local_workflows: workflows,
            src: src.map(SourceIndex::new),
            online: None,
            comments: None,
            in_run_script: false,
            ti_fixes: Vec::new(),
        }
    }

    fn report(&mut self, id: &str, pos: Pos, msg: impl Into<String>) {
        self.base.report_id(id, pos, msg);
    }

    /// `getActionOutputsType`: the type of `outputs.<output name>` of the step.
    fn get_action_outputs_type(&self, spec: Option<&Str>) -> ObjectType {
        let Some(spec) = spec else { return ObjectType::new_map(ExprType::String) };

        if canon_local_uses_spec(&spec.value).is_some() {
            // A broken metadata file is reported by the action rule at every use of the action (see
            // RuleAction.reportOnce). Reporting it here too made the report depend on which rule searched first.
            return match self.local_actions.lookup(&spec.value) {
                Ok(Some(meta)) => type_of_action_outputs(&meta),
                _ => ObjectType::new_map(ExprType::String),
            };
        }

        // github-script action allows to set any outputs through calling `core.setOutput` directly.
        // So any `outputs.*` properties should be accepted (#104)
        if spec.value.starts_with("actions/github-script@") {
            return ObjectType::new_empty();
        }

        // When the action run at this step is a popular action, we know what outputs are set by it.
        // Set the output names to `steps.{step_id}.outputs.{name}`.
        // A version tag more specific than the major version (v4.2.4) stands for the major version. A version
        // comment of a commit does not: an output reported from a comment that went stale could not say so.
        let known = |s: &str| popular_action(s).is_some();
        if let Some(ps) = resolve_popular_spec(&UsesRef::parse(&spec.value), Some(spec), None, known)
            && let Some(a) = popular_action(&ps.key)
        {
            if a.skip_outputs {
                return ObjectType::new_empty();
            }
            return ObjectType::new_strict(
                a.outputs.iter().map(|(n, _)| (n.to_lowercase(), ExprType::String)).collect(),
            );
        }

        if let Some(t) = self.remote_action_outputs_type(spec) {
            return t;
        }

        ObjectType::new_map(ExprType::String)
    }

    /// `remoteActionOutputsType`: the type of `steps.<id>.outputs` of an action which is not in the data set, from
    /// its action.yml read from GitHub with --online. It is `None` when the outputs cannot be told: the checks are
    /// off, the metadata cannot be read, or the action may set outputs which it does not declare. Only a composite
    /// action has no other outputs than the ones it declares. A JavaScript or Docker action can set any output with
    /// `core.setOutput` or `$GITHUB_OUTPUT`, declared or not (tj-actions/changed-files sets one per key of its
    /// `files_yaml`, dorny/paths-filter one per filter), so nothing is known about its outputs.
    fn remote_action_outputs_type(&self, spec: &Str) -> Option<ObjectType> {
        let online = self.online.as_ref()?;
        let r = UsesRef::parse(&spec.value);
        if !remote_action_lookup(&r) {
            return None;
        }
        // An action of the data set is not read from GitHub: the data set has what there is to know about it, and
        // the action rule checks its inputs with it. The outputs of a commit are not typed from its version comment
        // (see getActionOutputsType), but the comment still tells that the action is in the data set.
        if resolve_popular_spec(&r, Some(spec), self.comments.as_ref(), known_popular_action).is_some() {
            return None;
        }
        let meta = match remote_action(online, &r.owner, &r.repo, &r.subpath, &r.reference) {
            Ok(Some(m)) => m,
            res => {
                if self.base.debug_enabled() {
                    let err = res.err().map_or_else(|| "<nil>".to_string(), |e| e.to_string());
                    self.base.debug(&format!("{}: no action metadata to type the outputs with: {err}", r.raw));
                }
                return None;
            }
        };
        if meta.runs.using != "composite" {
            return None;
        }
        Some(type_of_action_outputs(&meta))
    }

    /// `remoteWorkflowMetadata`: what the reusable workflow of another repository declares, read from GitHub with
    /// --online, or `None` when the checks are off or it is not known.
    fn remote_workflow_metadata(&self, uses: &Str) -> Option<Arc<ReusableWorkflowMetadata>> {
        let online = self.online.as_ref()?;
        let r = UsesRef::parse(&uses.value);
        if !remote_workflow_lookup(&r) {
            return None;
        }
        match remote_workflow(online, &r.owner, &r.repo, &r.subpath, &r.reference) {
            Ok(m) => m,
            Err(e) => {
                if self.base.debug_enabled() {
                    self.base.debug(&format!("{}: no workflow metadata to type the call with: {e}", r.raw));
                }
                None
            }
        }
    }

    /// `getWorkflowCallOutputsType`.
    fn get_workflow_call_outputs_type(&mut self, uses: Option<&Str>) -> ObjectType {
        let Some(uses) = uses else { return ObjectType::new_map(ExprType::String) };
        let m = match self.local_workflows.find_metadata(&uses.value) {
            Ok(m) => m,
            Err(e) => {
                self.report("invalid-local-workflow", uses.pos, e);
                return ObjectType::new_map(ExprType::String);
            }
        };
        let m = match m {
            Some(m) => Some(m),
            None => self.remote_workflow_metadata(uses),
        };
        let Some(m) = m else { return ObjectType::new_map(ExprType::String) };
        ObjectType::new_strict(m.outputs.keys().map(|n| (n.clone(), ExprType::String)).collect())
    }

    fn check_one_expression(&mut self, s: Option<&Str>, what: &str, workflow_key: &str) -> Option<ExprType> {
        // checkString is not available since it checks types for embedding values into a string
        let s = s?;
        let (ts, ok) = self.check_exprs_in(s, false, workflow_key);
        if !ok {
            return None;
        }
        if ts.len() != 1 {
            // This case should be unreachable since only one ${{ }} is included is checked by parser
            self.report(
                "expression-type",
                s.pos,
                format!(
                    "one ${{{{ }}}} expression should be included in {} value but got {} expressions",
                    go_quote(what),
                    ts.len()
                ),
            );
            return None;
        }
        ts.into_iter().next().map(|t| t.ty)
    }

    fn check_object_ty(&mut self, ty: Option<ExprType>, pos: Pos, what: &str) -> Option<ExprType> {
        let ty = ty?;
        match ty {
            ExprType::Object(_) | ExprType::Any => Some(ty),
            _ => {
                self.report(
                    "expression-type",
                    pos,
                    format!("type of expression at {} must be object but found type {ty}", go_quote(what)),
                );
                None
            }
        }
    }

    fn check_array_ty(&mut self, ty: Option<ExprType>, pos: Pos, what: &str) -> Option<ExprType> {
        let ty = ty?;
        match ty {
            ExprType::Array(_) | ExprType::Any => Some(ty),
            _ => {
                self.report(
                    "expression-type",
                    pos,
                    format!("type of expression at {} must be array but found type {ty}", go_quote(what)),
                );
                None
            }
        }
    }

    fn check_number_ty(&mut self, ty: Option<ExprType>, pos: Pos, what: &str) -> Option<ExprType> {
        let ty = ty?;
        match ty {
            ExprType::Number | ExprType::Any => Some(ty),
            _ => {
                self.report(
                    "expression-type",
                    pos,
                    format!("type of expression at {} must be number but found type {ty}", go_quote(what)),
                );
                None
            }
        }
    }

    fn check_object_expression(&mut self, s: Option<&Str>, what: &str, workflow_key: &str) -> Option<ExprType> {
        let ty = self.check_one_expression(s, what, workflow_key)?;
        self.check_object_ty(Some(ty), s?.pos, what)
    }

    fn check_array_expression(&mut self, s: Option<&Str>, what: &str, workflow_key: &str) -> Option<ExprType> {
        let ty = self.check_one_expression(s, what, workflow_key)?;
        self.check_array_ty(Some(ty), s?.pos, what)
    }

    fn check_number_expression(&mut self, s: Option<&Str>, what: &str, workflow_key: &str) -> Option<ExprType> {
        let ty = self.check_one_expression(s, what, workflow_key)?;
        self.check_number_ty(Some(ty), s?.pos, what)
    }

    /// `checkStringOrObjectExpression`: a value which is a string or a mapping and is written as one expression,
    /// such as `concurrency: ${{ ... }}`. The expression can evaluate to either.
    fn check_string_or_object_expression(&mut self, s: &Str, workflow_key: &str) {
        let (ts, ok) = self.check_exprs_in(s, false, workflow_key);
        if !ok {
            return;
        }
        let ts: Vec<TypedExpr> = ts.into_iter().filter(|t| !matches!(t.ty, ExprType::Object(_))).collect();
        self.check_template_evaluated_type(&ts);
    }

    fn check_env(&mut self, env: Option<&Env>, workflow_key: &str) {
        let Some(env) = env else { return };
        if let Some(vars) = &env.vars {
            for e in vars.values() {
                self.check_string(Some(&e.name), workflow_key);
                self.check_string(Some(&e.value), workflow_key);
            }
            for v in &env.inserts {
                self.check_object_expression(Some(v), "${{ insert }}", workflow_key);
            }
            return;
        }
        // When form of "env: ${{...}}"
        self.check_object_expression(env.expression.as_ref(), "env", workflow_key);
    }

    fn check_container(&mut self, c: Option<&Container>, workflow_key: &str, child_prefix: &str) {
        let Some(c) = c else { return };
        let mut child = workflow_key.to_string();
        if !child_prefix.is_empty() {
            child.push('.');
            child.push_str(child_prefix);
        }
        if let Some(e) = &c.expression {
            // `container: ${{ ... }}` is an image name or a whole configuration. Image is the same expression.
            self.check_string_or_object_expression(e, workflow_key);
        } else {
            self.check_string(c.image.as_ref(), workflow_key);
        }
        if let Some(cred) = &c.credentials {
            let k = format!("{child}.credentials"); // e.g. jobs.<job_id>.container.credentials
            if cred.expression.is_some() {
                self.check_object_expression(cred.expression.as_ref(), "credentials", &k);
            } else {
                self.check_string(cred.username.as_ref(), &k);
                self.check_string(cred.password.as_ref(), &k);
            }
        }
        self.check_env(c.env.as_ref(), &format!("{child}.env.<env_id>")); // e.g. jobs.<job_id>.container.env.<env_id>
        self.check_strings(c.ports.as_deref(), workflow_key);
        self.check_array_expression(c.ports_expression.as_ref(), "ports", workflow_key);
        self.check_strings(c.volumes.as_deref(), workflow_key);
        self.check_array_expression(c.volumes_expression.as_ref(), "volumes", workflow_key);
        self.check_string(c.options.as_ref(), workflow_key);
        self.check_string(c.command.as_ref(), workflow_key);
        self.check_string(c.entrypoint.as_ref(), workflow_key);
    }

    fn check_concurrency(&mut self, c: Option<&Concurrency>, workflow_key: &str) {
        let Some(c) = c else { return };
        if let Some(e) = &c.expression {
            // `concurrency: ${{ ... }}` is a group name or a whole configuration. Group is the same expression.
            self.check_string_or_object_expression(e, workflow_key);
        } else {
            self.check_string(c.group.as_ref(), workflow_key);
        }
        self.check_bool(c.cancel_in_progress.as_ref(), workflow_key);
        self.check_string(c.queue.as_ref(), workflow_key);
    }

    fn check_defaults(&mut self, d: Option<&Defaults>, workflow_key: &str) {
        let Some(run) = d.and_then(|d| d.run.as_ref()) else { return };
        if run.expression.is_some() {
            // `run: ${{ ... }}`. Shell and WorkingDirectory are the same expression.
            self.check_object_expression(run.expression.as_ref(), "run", workflow_key);
            return;
        }
        self.check_string(run.shell.as_ref(), workflow_key);
        self.check_string(run.working_directory.as_ref(), workflow_key);
    }

    fn check_workflow_call(&mut self, c: Option<&WorkflowCall>) {
        let Some(c) = c else { return };
        let Some(uses) = &c.uses else { return };

        self.check_uses_string(Some(uses));

        let (mut m, failed) = match self.local_workflows.find_metadata(&uses.value) {
            Ok(m) => (m, false),
            Err(e) => {
                self.report("invalid-local-workflow", uses.pos, e);
                (None, true)
            }
        };
        let mut where_ = "";
        if m.is_none() && !failed {
            m = self.remote_workflow_metadata(uses);
            if m.is_some() {
                where_ = " (read from GitHub with --online)";
            }
        }

        for (n, i) in c.inputs.iter().flatten() {
            let ts = self.check_string(Some(&i.value), "jobs.<job_id>.with.<input_id>");

            let Some(m) = &m else { continue };
            let Some(mi) = m.inputs.get(n) else { continue };
            if mi.ty == ExprType::Any {
                continue;
            }

            let v = i.value.value.trim_matches(go_space);

            let mut ty = ExprType::String;
            match ts.len() {
                0 => {
                    if i.value.quoted {
                        // A quoted YAML scalar is a string even when its text reads like a bool, a number
                        // or null: "true" passed to a string input is fine.
                    } else if v == "null" {
                        ty = ExprType::Null;
                    } else if v == "true" || v == "false" {
                        ty = ExprType::Bool;
                    } else if go_parse_float(v).is_ok() {
                        ty = ExprType::Number;
                    }
                }
                1 if i.value.is_expression_assigned() => ty = ts[0].ty.clone(),
                _ => {}
            }

            if !mi.ty.assignable(&ty) {
                let msg = format!(
                    "input {} is typed as {} by reusable workflow {}{where_}. {ty} value cannot be assigned",
                    go_quote(&mi.name),
                    mi.ty,
                    go_quote(&uses.value),
                );
                self.report("workflow-input-type", i.value.pos, msg);
            }
        }

        for s in c.secrets.iter().flat_map(|m| m.values()) {
            self.check_string(Some(&s.value), "jobs.<job_id>.secrets.<secret_id>");
        }
    }

    fn check_snapshot(&mut self, s: Option<&Snapshot>) {
        let Some(s) = s else { return };
        self.check_if_condition(s.if_.as_ref(), "jobs.<job_id>.snapshot.if");
    }

    fn check_webhook_event_filter(&mut self, f: Option<&WebhookEventFilter>) {
        let Some(f) = f else { return };
        self.check_strings(Some(&f.values), "");
    }

    /// `checkUsesString`: an expression in the "uses" of a step or of a job which calls a reusable workflow. The
    /// action or the workflow is resolved when the workflow file is read, before any expression is evaluated, so the
    /// schema of the runner gives "uses" no context at all and the parser rejects every "${{ }}" in it ('A template
    /// expression is not allowed in this context'), whatever the expression is.
    /// https://github.com/actions/runner/blob/main/src/Sdk/WorkflowParser/workflow-v1.0.json (step-uses, workflow-job)
    fn check_uses_string(&mut self, s: Option<&Str>) {
        let Some(s) = s else { return };
        if !s.contains_expression() {
            return;
        }
        let parsed = placeholders(s);
        let mut off: isize = 0;
        if let Some(p) = parsed.list.first() {
            off = p.after as isize - 3;
        } else if parsed.failed {
            off = parsed.err_after as isize - 3;
        }
        let mut pos = s.pos;
        if let Some(src) = &self.src {
            let (line, col) = src.value_position(s, (off.max(0) as usize).min(s.value.len()));
            pos = Pos::new(line, col);
        }
        self.report(
            "context-availability",
            pos,
            "an expression is not allowed in \"uses\": the action or the reusable workflow is resolved when the workflow file is read, before any expression is evaluated. write the name of the action literally and choose its behavior with \"with:\"",
        );
    }

    fn check_strings(&mut self, ss: Option<&[Str]>, workflow_key: &str) {
        for s in ss.unwrap_or_default() {
            self.check_string(Some(s), workflow_key);
        }
    }

    fn check_if_condition(&mut self, s: Option<&Str>, workflow_key: &str) {
        let Some(s) = s else { return };

        // Note:
        // https://docs.github.com/en/actions/learn-github-actions/workflow-syntax-for-github-actions#jobsjob_idif
        //
        // > When you use expressions in an if conditional, you may omit the expression syntax (${{ }})
        // > because GitHub automatically evaluates the if conditional as an expression, unless the
        // > expression contains any operators. If the expression contains any operators, the expression
        // > must be contained within ${{ }} to explicitly mark it for evaluation.
        //
        // This document is actually wrong. Any strings without surrounding in ${{ }} are evaluated.
        let mut cond_ty: Option<ExprType> = None;
        if s.contains_expression() {
            let ts = self.check_string(Some(s), workflow_key);
            if ts.len() == 1 && s.is_expression_assigned() {
                cond_ty = Some(ts[0].ty.clone());
            }
        } else {
            let text = format!("{}}}}}", s.value); // }} is necessary since lexer lexes it as end of tokens
            let origin = Origin { s, base: 0, text: &text };
            self.bare_if = true;
            let (line, col) = self.origin_pos(&origin, 0);
            match cond_expr(s) {
                Err(e) => {
                    self.expr_error(&e, line, col, Some(&origin));
                    self.bare_if = false;
                    return;
                }
                Ok(expr) => {
                    let (ty, ok) =
                        self.check_semantics_of_expr_node(&expr, line, col, false, workflow_key, Some(&origin));
                    if ok {
                        cond_ty = Some(ty);
                    }
                }
            }
            self.bare_if = false;
        }

        if let Some(t) = cond_ty
            && !ExprType::Bool.assignable(&t)
        {
            self.report(
                "expression-type",
                s.pos,
                format!("\"if\" condition should be type \"bool\" but got type {}", go_quote(&t.to_string())),
            );
        }
    }

    fn check_template_evaluated_type(&mut self, ts: &[TypedExpr]) {
        for t in ts {
            if matches!(t.ty, ExprType::Object(_) | ExprType::Array(_) | ExprType::Null) {
                self.report(
                    "expression-type",
                    t.pos,
                    format!(
                        "object, array, and null values should not be evaluated in template with ${{{{ }}}} but evaluating the value of type {}",
                        t.ty
                    ),
                );
            }
        }
    }

    fn check_string(&mut self, s: Option<&Str>, workflow_key: &str) -> Vec<TypedExpr> {
        let Some(s) = s else { return Vec::new() };
        let (ts, ok) = self.check_exprs_in(s, false, workflow_key);
        if !ok {
            return Vec::new();
        }
        self.check_template_evaluated_type(&ts);
        ts
    }

    /// `checkScriptString`: a string which is run as code, whose untrusted inputs are reported.
    fn check_script_string(&mut self, s: Option<&Str>, workflow_key: &str) {
        let Some(s) = s else { return };
        let (ts, ok) = self.check_exprs_in(s, true, workflow_key);
        if !ok {
            return;
        }
        self.check_template_evaluated_type(&ts);
    }

    fn check_bool(&mut self, b: Option<&Bool>, workflow_key: &str) {
        let Some(e) = b.and_then(|b| b.expression.as_ref()) else { return };
        let Some(ty) = self.check_one_expression(Some(e), "bool value", workflow_key) else { return };
        if !matches!(ty, ExprType::Bool | ExprType::Any) {
            self.report("expression-type", e.pos, format!("type of expression must be bool but found type {ty}"));
        }
    }

    fn check_int(&mut self, i: Option<&Int>, workflow_key: &str) {
        let Some(i) = i else { return };
        self.check_number_expression(i.expression.as_ref(), "integer value", workflow_key);
    }

    fn check_float(&mut self, f: Option<&Float>, workflow_key: &str) {
        let Some(f) = f else { return };
        self.check_number_expression(f.expression.as_ref(), "float number value", workflow_key);
    }

    /// `checkExprsIn`. Positions inside the string are mapped back to the source through the position of the string
    /// and the way it is written (see [`Origin`]).
    fn check_exprs_in(&mut self, s: &Str, check_untrusted: bool, workflow_key: &str) -> (Vec<TypedExpr>, bool) {
        let full = s.value.as_str();
        let mut ts = Vec::new();
        let parsed = placeholders(s);
        for p in &parsed.list {
            let offset = p.after;
            let origin = Origin { s, base: offset, text: &full[offset..] };
            let (l, c) = self.origin_pos(&origin, 0);
            let nerrs = self.base.errs().len();
            let (ty, ok) =
                self.check_semantics_of_expr_node(&p.node, l, c, check_untrusted, workflow_key, Some(&origin));
            self.attach_template_injection_fix(check_untrusted, s, nerrs, offset - 3);
            if !ok {
                return (Vec::new(), false);
            }
            if p.n == 0 {
                return (Vec::new(), true);
            }
            let (dl, dc) = self.origin_pos(&origin, -3);
            ts.push(TypedExpr { ty, pos: Pos::new(dl, dc) });
        }
        if parsed.failed {
            let offset = parsed.err_after;
            let origin = Origin { s, base: offset, text: &full[offset..] };
            let (l, c) = self.origin_pos(&origin, 0);
            let nerrs = self.base.errs().len();
            if let Some(e) = &parsed.err {
                self.expr_error(e, l, c, Some(&origin));
            }
            self.attach_template_injection_fix(check_untrusted, s, nerrs, offset - 3);
            return (Vec::new(), false);
        }
        (ts, true)
    }

    /// `attachTemplateInjectionFix`: the template injection findings reported since the `nerrs`th finding get the fix
    /// of the expansion which starts at the offset of the `run:` script, once the workflow is visited
    /// ([`RuleExpression::plan_template_injection_fixes`]).
    fn attach_template_injection_fix(&mut self, check_untrusted: bool, s: &Str, nerrs: usize, start: usize) {
        if !check_untrusted || !self.in_run_script || self.src.is_none() {
            return;
        }
        let script = s as *const Str as usize;
        for (i, e) in self.base.errs().iter().enumerate().skip(nerrs) {
            if e.id == "template-injection" {
                self.ti_fixes.push(TiFixSite { script, err: i, start });
            }
        }
    }

    /// The fixes of the template injection findings of the `run:` scripts (`rule.fixPlan`), planned once for each
    /// script with the workflow, the job and the step of the script, as v2 plans them when it reports the finding.
    fn plan_template_injection_fixes(&mut self, wf: &Workflow) {
        if self.ti_fixes.is_empty() {
            return;
        }
        let sites = std::mem::take(&mut self.ti_fixes);
        let Some(src) = self.src.take() else { return };
        fn steps<'w>(steps: &'w [Step], out: &mut Vec<&'w Step>) {
            for s in steps {
                out.push(s);
                if let Some(Exec::Parallel(p)) = &s.exec {
                    steps_of(p.steps.as_deref(), out);
                }
            }
        }
        fn steps_of<'w>(s: Option<&'w [Step]>, out: &mut Vec<&'w Step>) {
            steps(s.unwrap_or_default(), out);
        }
        for job in wf.jobs.iter().flat_map(|m| m.values()) {
            let mut all = Vec::new();
            steps_of(job.steps.as_deref(), &mut all);
            // the matrix of the job is looked at once (`rule.tiMatrix`)
            let matrix = std::cell::RefCell::new(std::collections::HashMap::new());
            for step in all {
                let Some(Exec::Run(run)) = &step.exec else { continue };
                let Some(script) = &run.run else { continue };
                let addr = script as *const Str as usize;
                if !sites.iter().any(|t| t.script == addr) {
                    continue;
                }
                let ctx = template_injection::TiContext {
                    wf: Some(wf),
                    job: Some(job),
                    step: Some(step),
                    matrix: Some(&matrix),
                    outsider_text: false,
                };
                let plan = template_injection::plan_template_injection_fixes(&template_injection::TiFixInput {
                    idx: &src,
                    ctx: &ctx,
                    cfg: self.base.config(),
                    s: script,
                    run: Some(run),
                });
                for t in sites.iter().filter(|t| t.script == addr) {
                    let e = &mut self.base.errs_mut()[t.err];
                    plan.apply(e, t.start);
                }
            }
        }
        self.src = Some(src);
    }

    /// `originPos`: the source position of the byte at the offset `delta` from the start of the expression text.
    fn origin_pos(&self, o: &Origin<'_>, delta: isize) -> (usize, usize) {
        let off = (o.base as isize + delta).max(0) as usize;
        value_position(self.src.as_ref(), o.s, off.min(o.s.value.len()))
    }

    /// `exprPos`: converts a position in an expression to a position in the source. The line and the column are
    /// relative to the text of the expression. A multi-line scalar is followed line by line, so the position is on
    /// the line of the text in the file. `line_base` and `col_base` are the position of the start of the
    /// expression, which is used when the origin of the text is not known.
    fn expr_pos(&self, line: usize, col: usize, line_base: usize, col_base: usize, origin: Option<&Origin<'_>>) -> Pos {
        if let Some(o) = origin {
            let (l, c) = self.origin_pos(o, expr_text_offset(o.text, line, col) as isize);
            return Pos::new(l, c);
        }
        convert_expr_line_col_to_pos(line, col, line_base, col_base)
    }

    fn expr_error(&mut self, err: &ExprError, line_base: usize, col_base: usize, origin: Option<&Origin<'_>>) {
        let pos = self.expr_pos(err.line, err.column, line_base, col_base, origin);
        self.report(err.id, pos, err.message.clone());
    }

    fn check_semantics_of_expr_node(
        &mut self,
        expr: &ExprNode,
        line: usize,
        col: usize,
        check_untrusted: bool,
        workflow_key: &str,
        origin: Option<&Origin<'_>>,
    ) -> (ExprType, bool) {
        let cfg = self.base.config();
        let v = cfg.and_then(|c| c.config_variables.clone());
        let s = cfg.and_then(|c| c.config_secrets.clone());
        let mut c = ExprSemanticsChecker::new(check_untrusted, v, s);
        if let Some(t) = &self.matrix_ty {
            c.update_matrix(t.clone());
        }
        if let Some(t) = &self.steps_ty {
            c.update_steps(t.clone());
        }
        if let Some(t) = &self.needs_ty {
            c.update_needs(t.clone());
        }
        if let Some(t) = &self.secrets_ty {
            c.update_secrets(t.clone());
        }
        if let Some(t) = &self.inputs_ty {
            c.update_inputs(t.clone());
        }
        if let Some(t) = &self.dispatch_inputs_ty {
            c.update_dispatch_inputs(t.clone());
        }
        if let Some(t) = &self.jobs_ty {
            c.update_jobs(t.clone());
        }
        c.set_event_payload(self.payload.clone());
        let composite = self.in_workflow && self.composite;
        let mut dropped: Vec<&str> = Vec::new(); // the contexts which a composite action does not get here
        if !workflow_key.is_empty() {
            let (ctx, sp) = action_key_availability(workflow_key)
                .or_else(|| workflow_key_availability(workflow_key))
                .unwrap_or((&[], &[]));
            if ctx.is_empty() {
                self.base
                    .debug(&format!("No context availability was found for workflow key {}", go_quote(workflow_key)));
            }
            let mut ctx: Vec<&str> = ctx.to_vec();
            if composite {
                let narrowed = composite_contexts(&ctx, self.bare_if);
                for n in &ctx {
                    if !narrowed.contains(n) {
                        dropped.push(n);
                    }
                }
                ctx = narrowed;
            }
            c.set_context_availability(&ctx);
            c.set_special_function_availability(sp);
        }

        let (ty, mut errs) = c.check(expr);
        if composite {
            errs = composite_expr_errors(errs, &dropped);
        }
        let mut ok = true;
        for mut err in errs {
            if err.id == "template-injection" && self.in_workflow && !self.caller_warning.is_empty() {
                err.message.push_str(". ");
                err.message.push_str(&self.caller_warning);
            }
            self.expr_error(&err, line, col, origin);
            // A potentially untrusted input is a finding about the script, not an error of the expression.
            // The other expressions of the script are still checked.
            if err.id != "template-injection" {
                ok = false;
            }
        }

        let cfg = config_or_default(self.base.config());
        let ternary = cfg.rule_enabled("unsound-ternary");
        let obfuscation = cfg.rule_enabled("obfuscation");
        if ternary {
            self.check_falsy_ternary(expr, line, col, origin);
        }
        if obfuscation {
            for (l, c, msg) in obfuscation::expression_findings(expr, workflow_key) {
                let pos = self.expr_pos(l, c, line, col, origin);
                self.report("obfuscation", pos, msg);
            }
        }

        (ty, ok)
    }

    /// `checkFalsyTernary`: reports `cond && <falsy literal> || other`. The `a && b || c` idiom works as a ternary
    /// operator only when `b` is truthy. When `b` is a literal which is always falsy (`''`, `0`, `false`, `null`),
    /// the expression always evaluates to `c`. (rhysd/actionlint#440)
    fn check_falsy_ternary(&mut self, expr: &ExprNode, line: usize, col: usize, origin: Option<&Origin<'_>>) {
        let mut found = Vec::new();
        visit_expr_node(expr, |n, _, entering| {
            if !entering {
                return;
            }
            let ExprNode::LogicalOp { kind: LogicalOpKind::Or, left, .. } = n else { return };
            let ExprNode::LogicalOp { kind: LogicalOpKind::And, right, .. } = &**left else { return };
            // `a && b && c` may be parsed as `a && (b && c)`. The last operand decides the value when all are truthy.
            let mut last: &ExprNode = right;
            while let ExprNode::LogicalOp { kind: LogicalOpKind::And, right, .. } = last {
                last = right;
            }
            if !is_falsy_literal(last) {
                return;
            }
            let tok = last.token();
            found.push((tok.line, tok.column, tok.value.clone()));
        });
        for (l, c, v) in found {
            let pos = self.expr_pos(l, c, line, col, origin);
            self.report(
                "unsound-ternary",
                pos,
                format!(
                    "value {} after && is always falsy so the expression always evaluates to the value after ||. \"a && b || c\" works as a ternary only when b is truthy",
                    go_quote(&v)
                ),
            );
        }
    }

    /// `calcNeedsType`: https://docs.github.com/en/actions/learn-github-actions/contexts#needs-context
    fn calc_needs_type(&mut self, job: &Job) -> ObjectType {
        let mut o = ObjectType::new_empty_strict();
        self.populate_dependant_needs_types(&mut o, job);
        o
    }

    fn populate_dependant_needs_types(&mut self, out: &mut ObjectType, job: &Job) {
        for id in job.needs.iter().flatten() {
            let i = id.value.to_lowercase(); // ID is case insensitive
            if i == job.id.value {
                continue; // When cyclic dependency exists. This does not happen normally.
            }
            if out.props.contains_key(&i) {
                continue; // Already added
            }
            let Some(j) = self.jobs.get(&i) else { continue };
            let outputs = match &j.call {
                None => ObjectType::new_strict(j.outputs.iter().map(|n| (n.clone(), ExprType::String)).collect()),
                Some(uses) => {
                    let uses = uses.clone();
                    self.get_workflow_call_outputs_type(uses.as_ref())
                }
            };
            out.props.insert(i, ExprType::Object(strict_outputs_result(outputs)));
            // Do not collect outputs type from parent of parent recursively. (#151)
        }
    }

    fn check_matrix_expression(&mut self, expr: &Str) -> ObjectType {
        let ty = self.check_object_expression(Some(expr), "matrix", "jobs.<job_id>.strategy");
        let Some(ExprType::Object(mut mat)) = ty else { return ObjectType::new_empty() };

        // Consider properties in include section elements since 'include' section adds matrix values
        if let Some(inc) = mat.props.remove("include")
            && let ExprType::Array(a) = inc
            && let ExprType::Object(o) = *a.elem
        {
            for (n, p) in o.props {
                let merged = match mat.props.remove(&n) {
                    None => p,
                    Some(t) => t.merge(p),
                };
                mat.props.insert(n, merged);
            }
        }
        mat.props.remove("exclude");
        mat
    }

    fn check_matrix(&mut self, m: &Matrix) -> ObjectType {
        if let Some(e) = &m.expression {
            return self.check_matrix_expression(e);
        }

        // Check types of "exclude" but they are not used to guess type of matrix
        if let Some(ex) = &m.exclude {
            if let Some(e) = &ex.expression {
                if let Some(ExprType::Array(a)) =
                    self.check_array_expression(Some(e), "exclude", "jobs.<job_id>.strategy")
                {
                    self.check_object_ty(Some(*a.elem), e.pos, "exclude");
                }
            } else {
                for combi in &ex.combinations {
                    if combi.expression.is_some() {
                        self.check_object_expression(combi.expression.as_ref(), "exclude", "jobs.<job_id>.strategy");
                        continue;
                    }
                    for a in combi.assigns.iter().flat_map(|m| m.values()) {
                        self.check_raw_yaml_value(&a.value);
                    }
                }
            }
        }

        let mut o = ObjectType::new_empty_strict();
        for (n, r) in m.rows.iter().flatten() {
            let t = self.check_matrix_row(r);
            o.props.insert(n.clone(), t);
        }

        let Some(inc) = &m.include else { return o };

        if inc.expression.is_some() {
            if let Some(ExprType::Array(a)) =
                self.check_one_expression(inc.expression.as_ref(), "include", "jobs.<job_id>.strategy")
                && let ExprType::Object(ret) = ExprType::Object(o).merge(*a.elem)
            {
                return ret;
            }
            return ObjectType::new_empty();
        }

        for combi in &inc.combinations {
            if combi.expression.is_some() {
                // v2 checks the expression of the include section here, which is not set in this branch, so the
                // expression of the combination is not checked
                let Some(ty) = self.check_one_expression(
                    inc.expression.as_ref(),
                    "matrix combination at element of include section",
                    "jobs.<job_id>.strategy",
                ) else {
                    continue;
                };
                match ExprType::Object(o.clone()).merge(ty) {
                    ExprType::Object(merged) => o = merged,
                    _ => o.set_loose(),
                }
                continue;
            }

            for (n, assign) in combi.assigns.iter().flatten() {
                let mut ty = self.check_raw_yaml_value(&assign.value);
                if let Some(t) = o.props.remove(n) {
                    // When the combination exists in 'matrix' section, merge type with existing one
                    ty = t.merge(ty);
                }
                o.props.insert(n.clone(), ty);
            }
        }
        o
    }

    fn check_matrix_row(&mut self, r: &MatrixRow) -> ExprType {
        if r.expression.is_some() {
            if let Some(ExprType::Array(a)) =
                self.check_array_expression(r.expression.as_ref(), "matrix row", "jobs.<job_id>.strategy")
            {
                return *a.elem;
            }
            return ExprType::Any;
        }

        let mut ty: Option<ExprType> = None;
        for v in &r.values {
            let t = self.check_raw_yaml_value(v);
            ty = Some(match ty {
                None => t,
                Some(prev) => prev.merge(t),
            });
        }
        ty.unwrap_or(ExprType::Any) // No element
    }

    fn check_workflow_call_outputs(
        &mut self,
        outputs: Option<&indexmap::IndexMap<String, WorkflowCallEventOutput>>,
        w: &Workflow,
    ) {
        let Some(outputs) = outputs else { return };
        let Some(jobs) = &w.jobs else { return };
        if outputs.is_empty() || jobs.is_empty() {
            return;
        }

        let mut props = BTreeMap::new();
        for (n, j) in jobs {
            let o = if j.workflow_call.is_some() {
                // Outputs are not defined in jobs.<job_id> section when it is reusable workflow call.
                ObjectType::new_empty()
            } else {
                ObjectType::new_strict(
                    j.outputs.iter().flat_map(|m| m.keys()).map(|n| (n.clone(), ExprType::String)).collect(),
                )
            };
            props.insert(n.clone(), ExprType::Object(strict_outputs_result(o)));
        }
        self.jobs_ty = Some(ObjectType::new_strict(props));

        for o in outputs.values() {
            self.check_string(o.value.as_ref(), "on.workflow_call.outputs.<output_id>.value");
        }
    }

    fn check_raw_yaml_value(&mut self, v: &RawYamlValue) -> ExprType {
        match v {
            RawYamlValue::Object { props, .. } => {
                let mut m = BTreeMap::new();
                for (k, p) in props {
                    let t = self.check_raw_yaml_value(p);
                    m.insert(k.clone(), t);
                }
                ExprType::Object(ObjectType::new_strict(m))
            }
            RawYamlValue::Array { elems, .. } => {
                let Some((first, rest)) = elems.split_first() else { return ExprType::array(ExprType::Any) };
                let mut elem = self.check_raw_yaml_value(first);
                for v in rest {
                    let t = self.check_raw_yaml_value(v);
                    elem = elem.merge(t);
                }
                ExprType::array(elem)
            }
            RawYamlValue::String { value, string_tag, pos, .. } => self.check_raw_yaml_string(value, *string_tag, *pos),
        }
    }

    fn check_raw_yaml_string(&mut self, value: &str, string_tag: bool, pos: Pos) -> ExprType {
        let s = Str { value: value.to_string(), pos, ..Default::default() };
        let (ts, ok) = self.check_exprs_in(&s, false, "jobs.<job_id>.strategy");

        if is_expr_assigned(value) {
            if !ok || ts.len() != 1 {
                return ExprType::Any;
            }
            return ts.into_iter().next().map_or(ExprType::Any, |t| t.ty);
        }

        // A scalar tagged as `!!str` is a string even when it looks like a number or a boolean. (#250)
        if string_tag {
            return ExprType::String;
        }

        let s = value.trim_matches(go_space);
        // Note that keywords are case sensitive. TRUE, FALSE, NULL are invalid named value.
        if s == "true" || s == "false" {
            return ExprType::Bool;
        }
        if s == "null" {
            return ExprType::Null;
        }
        if go_parse_float(s).is_ok() {
            return ExprType::Number;
        }
        ExprType::String
    }

    /// `visitActionPre`: checks the parts of an action.yml which are not steps: the defaults of the inputs. It also
    /// sets the type of the "inputs" context for the steps: every input of an action is a string.
    fn visit_action_pre(&mut self, a: &ActionFile) {
        // The default of an input is evaluated before the inputs exist
        self.inputs_ty = Some(ObjectType::new_empty_strict());
        // The matrix of the job which calls the action is not known here
        self.matrix_ty = Some(ObjectType::new_empty());
        for i in &a.inputs {
            self.check_string(i.default.as_ref(), ACTION_INPUT_DEFAULT_KEY);
        }

        let ity = a.inputs.iter().map(|i| (i.id.value.to_lowercase(), ExprType::String)).collect();
        self.inputs_ty = Some(ObjectType::new_strict(ity));

        // The conditions of "pre" and "post" are expressions without "${{ }}", like the one of a step
        if let Some(r) = &a.runs {
            // The steps and the needs of the job which uses the action are not known either
            if !r.is_composite() {
                self.steps_ty = Some(ObjectType::new_empty());
                self.needs_ty = Some(ObjectType::new_empty());
            }
            self.check_if_condition(r.pre_if.as_ref(), ACTION_RUNS_IF_KEY);
            self.check_if_condition(r.post_if.as_ref(), ACTION_RUNS_IF_KEY);
            if !r.is_composite() {
                self.steps_ty = None;
                self.needs_ty = None;
            }
        }
        self.matrix_ty = None;
    }
}

/// The type of a job in the `needs` and `jobs` contexts: its outputs and its result.
fn strict_outputs_result(outputs: ObjectType) -> ObjectType {
    let mut p = BTreeMap::new();
    p.insert("outputs".to_string(), ExprType::Object(outputs));
    p.insert("result".to_string(), ExprType::String);
    ObjectType::new_strict(p)
}

fn is_falsy_literal(n: &ExprNode) -> bool {
    match n {
        ExprNode::Null { .. } => true,
        ExprNode::Bool { value, .. } => !value,
        ExprNode::Int { value, .. } => *value == 0,
        ExprNode::Float { value, .. } => *value == 0.0,
        ExprNode::String { value, .. } => value.is_empty(),
        _ => false,
    }
}

/// `convertExprLineColToPos`: line and column in ExprError are 1-based.
fn convert_expr_line_col_to_pos(line: usize, col: usize, line_base: usize, col_base: usize) -> Pos {
    Pos::new((line + line_base).saturating_sub(1), (col + col_base).saturating_sub(1))
}

/// `typeOfActionOutputs`.
fn type_of_action_outputs(meta: &ActionMetadata) -> ObjectType {
    // Some action sets outputs dynamically. Such outputs are not defined in action.yml. jactionlint
    // cannot check such outputs statically so it allows any props (#18)
    if meta.skip_outputs {
        return ObjectType::new_empty();
    }
    ObjectType::new_strict(meta.outputs().map(|(n, _)| (n.to_lowercase(), ExprType::String)).collect())
}

/// `compositeContexts`: narrows the contexts available to a step of a workflow job to those available in a
/// composite action. GitHub documents that the secrets context is not available, so a secret must be passed as an
/// input. The runner does not pass on the needs and vars contexts either: "Unrecognized named-value" stops the action
/// from loading when one is in run:, env:, with:, working-directory:, name:, continue-on-error:, the value of an
/// output, or an if: wrapped in ${{ }}. The one exception is the if: of a step without ${{ }}, which the runner
/// evaluates with the contexts of the job (#373).
/// https://docs.github.com/en/actions/reference/workflows-and-actions/contexts
fn composite_contexts<'a>(ctx: &[&'a str], bare_if: bool) -> Vec<&'a str> {
    ctx.iter()
        .copied()
        .filter(|c| match *c {
            "secrets" => false,
            "needs" | "vars" => bare_if,
            _ => true,
        })
        .collect()
}

/// `compositeExprErrors`: tells what to do instead when a composite action reads a context which the runner does not
/// pass on to it. `dropped` are the contexts which [`composite_contexts`] removed.
fn composite_expr_errors(errs: Vec<ExprError>, dropped: &[&str]) -> Vec<ExprError> {
    errs.into_iter()
        .map(|mut e| {
            if e.id == "context-availability" {
                for n in dropped {
                    let Some(rest) = e.message.strip_prefix(&format!("context \"{n}\" is not allowed here. ")) else {
                        continue;
                    };
                    e.message = if *n == "secrets" {
                        format!(
                            "context \"secrets\" is not allowed in a composite action because secrets are not passed to it. declare an input and let the workflow pass the secret with \"with:\". {rest}"
                        )
                    } else {
                        format!(
                            "context \"{n}\" is not allowed here in a composite action because the runner passes it only to the \"if:\" of a step without ${{{{ }}}}. declare an input and let the workflow pass the value with \"with:\". {rest}"
                        )
                    };
                    break;
                }
            }
            e
        })
        .collect()
}

/// `payloadOfWorkflow` (event_payload.go): what is known of `github.event` of the workflow, or `None` when nothing
/// is. It is known when every event of "on:" is a webhook event which has a schema. Nothing is known of the payloads
/// of workflow_call (the caller's), workflow_dispatch, repository_dispatch and schedule, nor when "on:" is empty or
/// has something else, and not of composite actions and reusable workflows, whose payload depends on the caller.
pub fn payload_of_workflow(w: &Workflow, strict: bool) -> Option<EventPayload> {
    if w.action.is_some() {
        return None;
    }
    let on = w.on.as_deref().filter(|on| !on.is_empty())?;
    let mut names = Vec::with_capacity(on.len());
    for e in on {
        let Event::Webhook(we) = e else { return None };
        names.push(we.hook.value.as_str());
    }
    payload_of_webhook_events(&names, strict)
}

/// `strictEventPayloads` (event_payload.go): whether the properties of `github.event` are the ones of the payloads
/// of the events of the workflow, and not of the payloads of all the events. An explicit "strict-event-payloads"
/// decides. Unset, the pedantic profile turns it on and the others leave it off.
pub fn strict_event_payloads(c: Option<&jactionlint_config::Config>) -> bool {
    if let Some(on) = c.and_then(|c| c.rule_option_bool("undefined-property", "strict-event-payloads")) {
        return on;
    }
    c.is_some_and(|c| c.profile == Some(jactionlint_config::registry::Profile::Pedantic))
}

impl Pass for RuleExpression {
    fn visit_workflow_pre(&mut self, n: &Workflow) -> VisitResult {
        self.comments = Some(n.comments.clone());
        self.payload = payload_of_workflow(n, strict_event_payloads(self.base.config()));
        self.composite = n.is_composite();
        self.caller_warning = n.caller_warning();
        self.jobs = n
            .jobs
            .iter()
            .flatten()
            .map(|(id, j)| {
                let info = JobInfo {
                    outputs: j.outputs.iter().flat_map(|m| m.keys()).cloned().collect(),
                    call: j.workflow_call.as_ref().map(|c| c.uses.clone()),
                };
                (id.clone(), info)
            })
            .collect();
        if let Some(a) = &n.action {
            self.action_outputs = Some(a.outputs.iter().map(|o| o.value.clone()).collect());
            self.in_workflow = true;
            self.visit_action_pre(a);
            return Ok(());
        }
        self.check_string(n.name.as_ref(), "");

        let on = n.on.as_deref().unwrap_or_default();
        // Declared workflow_call secrets are exhaustive only when no other event can trigger the workflow.
        let workflow_call_only = on.iter().all(|e| matches!(e, Event::WorkflowCall(_)));

        for e in on {
            match e {
                Event::Webhook(e) => {
                    self.check_strings(e.types.as_deref(), "");
                    self.check_webhook_event_filter(e.branches.as_ref());
                    self.check_webhook_event_filter(e.branches_ignore.as_ref());
                    self.check_webhook_event_filter(e.tags.as_ref());
                    self.check_webhook_event_filter(e.tags_ignore.as_ref());
                    self.check_webhook_event_filter(e.paths.as_ref());
                    self.check_webhook_event_filter(e.paths_ignore.as_ref());
                    self.check_strings(e.workflows.as_deref(), "");
                }
                Event::Schedule(e) => {
                    for s in &e.schedules {
                        self.check_string(s.cron.as_ref(), "");
                        self.check_string(s.timezone.as_ref(), "");
                    }
                }
                Event::WorkflowDispatch(e) => {
                    let mut ity = ObjectType::new_empty_strict();
                    for (id, i) in e.inputs.iter().flatten() {
                        self.check_string(i.description.as_ref(), "");
                        self.check_string(i.default.as_ref(), "");
                        self.check_bool(i.required.as_ref(), "");
                        self.check_strings(i.options.as_deref(), "");

                        let ty = match i.ty {
                            WorkflowDispatchEventInputType::Boolean => ExprType::Bool,
                            WorkflowDispatchEventInputType::Number => ExprType::Number,
                            WorkflowDispatchEventInputType::String
                            | WorkflowDispatchEventInputType::Choice
                            | WorkflowDispatchEventInputType::Environment => ExprType::String,
                            WorkflowDispatchEventInputType::None => ExprType::Any,
                        };
                        ity.props.insert(id.clone(), ty);
                    }
                    self.dispatch_inputs_ty = Some(ity);
                }
                Event::RepositoryDispatch(e) => self.check_strings(e.types.as_deref(), ""),
                Event::WorkflowCall(e) => {
                    // Set `inputs` context object before checking inputs since input's default values can refer
                    // `inputs` context.
                    self.inputs_ty = Some(ObjectType::new_empty_strict());

                    for i in e.inputs.iter().flatten() {
                        self.check_string(i.description.as_ref(), "");
                        // Check default value before setting type to the inputs because referring myself should
                        // cause an error.
                        let ts = self.check_string(i.default.as_ref(), "on.workflow_call.inputs.<inputs_id>.default");
                        let assigned = i.default.as_ref().is_some_and(Str::is_expression_assigned);
                        let default_pos = i.default.as_ref().map(|d| d.pos).unwrap_or_default();

                        let ty = match i.ty {
                            WorkflowCallEventInputType::String => ExprType::String,
                            WorkflowCallEventInputType::Boolean => {
                                if ts.len() == 1 && assigned && !matches!(ts[0].ty, ExprType::Bool | ExprType::Any) {
                                    self.report(
                                        "expression-type",
                                        default_pos,
                                        format!(
                                            "type of input {} must be bool but found type {}",
                                            go_quote(&i.name.value),
                                            ts[0].ty
                                        ),
                                    );
                                }
                                ExprType::Bool
                            }
                            WorkflowCallEventInputType::Number => {
                                if ts.len() == 1 && assigned && !matches!(ts[0].ty, ExprType::Number | ExprType::Any) {
                                    self.report(
                                        "expression-type",
                                        default_pos,
                                        format!(
                                            "type of input {} must be number but found type {}",
                                            go_quote(&i.name.value),
                                            ts[0].ty
                                        ),
                                    );
                                }
                                ExprType::Number
                            }
                            _ => ExprType::Any,
                        };
                        if let Some(t) = &mut self.inputs_ty {
                            t.props.insert(i.id.clone(), ty);
                        }
                    }

                    // When no secret is passed, secrets may be inherited from a caller of the workflow. So `secrets`
                    // context must be typed as { string => string }. `secrets` is None when `secrets:` does not
                    // exist. When it is an empty map, `secrets:` exists but it has no child.
                    if let Some(secrets) = &e.secrets {
                        let mut sty = ObjectType::new_empty_strict();
                        for (id, s) in secrets {
                            sty.props.insert(id.clone(), ExprType::String);
                            self.check_string(s.description.as_ref(), "");
                        }
                        if workflow_call_only && !n.inherited_secrets {
                            self.secrets_ty = Some(sty);
                        }
                    }

                    for o in e.outputs.iter().flat_map(|m| m.values()) {
                        self.check_string(o.description.as_ref(), "");
                        // o.value is checked in visit_workflow_post
                    }
                }
                Event::ImageVersion(e) => {
                    self.check_strings(e.names.as_deref(), "");
                    self.check_strings(e.versions.as_deref(), "");
                }
            }
        }

        self.check_string(n.run_name.as_ref(), "run-name");
        self.check_env(n.env.as_ref(), "env");

        self.check_defaults(n.defaults.as_ref(), "");
        self.check_concurrency(n.concurrency.as_ref(), "concurrency");

        self.in_workflow = true;
        Ok(())
    }

    fn visit_workflow_post(&mut self, n: &Workflow) -> VisitResult {
        self.plan_template_injection_fixes(n);
        if n.action.is_some() {
            self.in_workflow = false;
            return Ok(());
        }
        if let Some(e) = n.find_workflow_call_event() {
            self.check_workflow_call_outputs(e.outputs.as_ref(), n);
        }
        self.in_workflow = false;
        Ok(())
    }

    fn visit_job_pre(&mut self, n: &Job) -> VisitResult {
        // Type of needs must be resolved before resolving type of matrix because `needs` context can be used in
        // matrix configuration.
        self.needs_ty = Some(self.calc_needs_type(n));

        // Set matrix type at start of visit_job_pre because matrix values are available in jobs.<job_id> section.
        if let Some(s) = &n.strategy {
            if s.expression.is_some() {
                // `strategy: ${{ ... }}`: the matrix is whatever the expression says
                self.check_object_expression(s.expression.as_ref(), "strategy", "jobs.<job_id>.strategy");
                self.matrix_ty = Some(ObjectType::new_empty());
            } else if let Some(m) = &s.matrix {
                // Check and guess type of the matrix
                self.matrix_ty = Some(self.check_matrix(m));
            }
        }

        self.check_string(n.name.as_ref(), "jobs.<job_id>.name");
        self.check_strings(n.needs.as_deref(), "");

        if let Some(r) = &n.runs_on {
            if let Some(e) = &r.labels_expr {
                if let Some(ty) =
                    self.check_one_expression(Some(e), "runner label at \"runs-on\" section", "jobs.<job_id>.runs-on")
                {
                    let wrong = match &ty {
                        ExprType::Array(_) | ExprType::String | ExprType::Any => false,
                        // An object is the `group` and `labels` of the runs-on section. Only an object whose
                        // properties are all known and which has neither of them is a mistake.
                        ExprType::Object(o) => {
                            o.is_strict()
                                && !o.props.is_empty()
                                && !o.props.contains_key("group")
                                && !o.props.contains_key("labels")
                        }
                        _ => true,
                    };
                    if wrong {
                        self.report(
                            "expression-type",
                            e.pos,
                            format!(
                                "type of expression at \"runs-on\" must be string or array but found type {}",
                                go_quote(&ty.to_string())
                            ),
                        );
                    }
                }
            } else {
                for l in r.labels.iter().flatten() {
                    self.check_string(Some(l), "jobs.<job_id>.runs-on");
                }
            }
            self.check_string(r.group.as_ref(), "jobs.<job_id>.runs-on");
        }

        self.check_concurrency(n.concurrency.as_ref(), "jobs.<job_id>.concurrency");
        self.check_env(n.env.as_ref(), "jobs.<job_id>.env");
        self.check_defaults(n.defaults.as_ref(), "jobs.<job_id>.defaults.run");
        self.check_if_condition(n.if_.as_ref(), "jobs.<job_id>.if");

        if let Some(s) = &n.strategy {
            // Note: Types in "jobs.<job_id>.strategy.matrix" were checked by check_matrix
            self.check_bool(s.fail_fast.as_ref(), "jobs.<job_id>.strategy");
            self.check_int(s.max_parallel.as_ref(), "jobs.<job_id>.strategy");
        }

        self.check_bool(n.continue_on_error.as_ref(), "jobs.<job_id>.continue-on-error");
        self.check_float(n.timeout_minutes.as_ref(), "jobs.<job_id>.timeout-minutes");
        self.check_float(n.cancel_timeout_minutes.as_ref(), "jobs.<job_id>.timeout-minutes");
        self.check_container(n.container.as_ref(), "jobs.<job_id>.container", "");

        if let Some(s) = &n.services {
            self.check_object_expression(s.expression.as_ref(), "services", "jobs.<job_id>.services");
            for s in s.value.iter().flat_map(|m| m.values()) {
                self.check_container(Some(&s.container), "jobs.<job_id>.services", "<service_id>");
            }
        }

        self.check_workflow_call(n.workflow_call.as_ref());

        self.steps_ty = Some(ObjectType::new_empty_strict());

        if n.composite {
            // The matrix and the needs of the job which calls the action are not known here
            self.matrix_ty = Some(ObjectType::new_empty());
            self.needs_ty = Some(ObjectType::new_empty());
        }
        Ok(())
    }

    fn visit_job_post(&mut self, n: &Job) -> VisitResult {
        // The condition of 'snapshot' is evaluated after all steps are run, so it can use the 'steps' context
        self.check_snapshot(n.snapshot.as_ref());
        // 'environment' and 'outputs' sections are evaluated after all steps are run
        if let Some(e) = &n.environment {
            if let Some(x) = &e.expression {
                // `environment: ${{ ... }}` is a name or a whole configuration. Name is the same expression.
                self.check_string_or_object_expression(x, "jobs.<job_id>.environment");
            } else {
                self.check_string(e.name.as_ref(), "jobs.<job_id>.environment");
            }
            self.check_string(e.url.as_ref(), "jobs.<job_id>.environment.url");
            self.check_bool(e.deployment.as_ref(), "jobs.<job_id>.environment");
        }
        for o in n.outputs.iter().flat_map(|m| m.values()) {
            self.check_string(Some(&o.value), "jobs.<job_id>.outputs.<output_id>");
        }
        if n.composite
            && self.in_workflow
            && let Some(outputs) = self.action_outputs.clone()
        {
            // The outputs of a composite action are evaluated after all of its steps ran
            for o in &outputs {
                self.check_string(o.as_ref(), "jobs.<job_id>.steps.run");
            }
        }

        self.matrix_ty = None;
        self.steps_ty = None;
        self.needs_ty = None;
        Ok(())
    }

    fn visit_step(&mut self, n: &Step) -> VisitResult {
        self.check_string(n.name.as_ref(), "jobs.<job_id>.steps.name");
        self.check_if_condition(n.if_.as_ref(), "jobs.<job_id>.steps.if");

        let mut spec: Option<&Str> = None;
        match &n.exec {
            Some(Exec::Run(e)) => {
                self.in_run_script = true;
                self.check_script_string(e.run.as_ref(), "jobs.<job_id>.steps.run");
                self.in_run_script = false;
                self.check_string(e.shell.as_ref(), "");
                self.check_string(e.working_directory.as_ref(), "jobs.<job_id>.steps.working-directory");
            }
            Some(Exec::Action(e)) => {
                self.check_uses_string(e.uses.as_ref());
                self.check_object_expression(e.inputs_expression.as_ref(), "with", "jobs.<job_id>.steps.with");
                for v in &e.input_inserts {
                    self.check_object_expression(Some(v), "${{ insert }}", "jobs.<job_id>.steps.with");
                }
                for (name, i) in e.inputs.iter().flatten() {
                    if e.uses.as_ref().is_some_and(|u| is_code_exec_input(&u.value, name)) {
                        self.check_script_string(Some(&i.value), "jobs.<job_id>.steps.with");
                    } else {
                        self.check_string(Some(&i.value), "jobs.<job_id>.steps.with");
                    }
                }
                self.check_string(e.entrypoint.as_ref(), "jobs.<job_id>.steps.with");
                self.check_string(e.args.as_ref(), "jobs.<job_id>.steps.with");
                spec = e.uses.as_ref();
            }
            Some(Exec::Wait(e)) => {
                for name in e.names.iter().flatten() {
                    self.check_string(Some(name), STEP_PARALLEL_KEY);
                }
            }
            Some(Exec::Cancel(e)) => {
                self.check_string(e.name.as_ref(), STEP_PARALLEL_KEY);
            }
            Some(Exec::Parallel(_)) | None => {}
        }

        self.check_env(n.env.as_ref(), "jobs.<job_id>.steps.env"); // env: at step level can refer 'env' context (#158)
        self.check_bool(n.continue_on_error.as_ref(), "jobs.<job_id>.steps.continue-on-error");
        self.check_float(n.timeout_minutes.as_ref(), "jobs.<job_id>.steps.timeout-minutes");
        self.check_bool(n.background.as_ref(), STEP_PARALLEL_KEY);

        if let Some(id) = &n.id {
            if id.contains_expression() {
                self.check_string(Some(id), "");
                if let Some(t) = &mut self.steps_ty {
                    t.set_loose();
                }
            }
            // Step ID is case insensitive
            let outputs = self.get_action_outputs_type(spec);
            let mut p = BTreeMap::new();
            p.insert("outputs".to_string(), ExprType::Object(outputs));
            p.insert("conclusion".to_string(), ExprType::String);
            p.insert("outcome".to_string(), ExprType::String);
            if let Some(t) = &mut self.steps_ty {
                t.props.insert(id.value.to_lowercase(), ExprType::Object(ObjectType::new_strict(p)));
            }
        }
        Ok(())
    }
}

impl Rule for RuleExpression {
    fn base(&self) -> &RuleBase {
        &self.base
    }
    fn base_mut(&mut self) -> &mut RuleBase {
        &mut self.base
    }
}

fn new(env: &mut RuleEnv<'_>) -> Vec<Box<dyn Rule>> {
    let mut r = RuleExpression::new(env.local_actions.clone(), env.local_reusable_workflows.clone(), Some(env.src));
    r.online = env.online.clone();
    vec![Box::new(r), template_injection::new_rule(env)]
}

pub static FACTORY: RuleFactory = RuleFactory {
    name: "expression",
    ids: &[
        "context-availability",
        "expression-syntax",
        "expression-type",
        "invalid-function-call",
        "template-injection",
        "undefined-function",
        "undefined-property",
        "unsound-ternary",
        "workflow-input-type",
    ],
    action: ActionScope::Applies,
    action_except: &[],
    new,
};

#[cfg(test)]
mod tests;
