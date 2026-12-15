//! The port of runner_labels_static.go: the labels which the expression of a `runs-on:` label can have, when the
//! repository tells them all. Its only user is superfluous-actions.

use jactionlint_core::gofmt::{go_equal_fold, go_to_lower};
use jactionlint_expr::eval::{Value, from_json};
use jactionlint_expr::{ExprNode, LogicalOpKind};
use jactionlint_workflow::ast::{Event, Job, RawYamlValue, Str, Workflow, WorkflowCallEventInput, contains_expression};

use crate::rules::unpinned_images::matrix_images;
use crate::support::exprs::template_exprs;
use crate::support::helpers::only_workflow_call;
use crate::support::refs::chain_of;

/// `maxRunnerLabels`: how many labels a runs-on expression is resolved to at most.
const MAX_RUNNER_LABELS: usize = 64;

/// `maxRunnerDepth`: how deep fromJSON() and the values that callers pass down are followed.
const MAX_RUNNER_DEPTH: usize = 4;

/// What [`RunnerScope`] reads of the workflow of the job: the callers of a reusable workflow which only
/// workflow_call starts, when they are all known, and the inputs of its workflow_call. A pass gets the workflow for
/// one call only, so the rule keeps a copy of this when it enters the workflow.
#[derive(Debug, Clone, Default)]
pub struct CallerInputs {
    caller_jobs: Vec<Job>,
    inputs: Vec<WorkflowCallEventInput>,
}

impl CallerInputs {
    /// What `inputLabels` reads of the workflow, or `None` when it cannot resolve an input: the workflow is not only
    /// called, or its callers are not all known.
    pub fn of(w: &Workflow) -> Option<CallerInputs> {
        if w.caller_jobs.is_empty() || !w.caller_events.as_ref().is_some_and(|c| c.known) || !only_workflow_call(w) {
            return None;
        }
        let mut inputs = Vec::new();
        for e in w.on.iter().flatten() {
            if let Event::WorkflowCall(c) = e {
                inputs.extend(c.inputs.iter().flatten().cloned());
            }
        }
        Some(CallerInputs { caller_jobs: w.caller_jobs.clone(), inputs })
    }
}

/// `runnerScope`: where the labels of a `runs-on:` expression are looked up: the matrix of the job, and, for the
/// inputs of a reusable workflow, the jobs of the repository that call it.
#[derive(Clone, Copy, Default)]
pub struct RunnerScope<'a> {
    pub job: Option<&'a Job>,
    /// The workflow of the job. `None` for the job of a caller, whose own inputs are not looked up.
    pub wf: Option<&'a CallerInputs>,
}

impl RunnerScope<'_> {
    /// `staticRunnerLabels`: every label the expression of a runs-on label can have, or `None` when some value is not
    /// known. It is not an evaluator: a condition is never evaluated, `cond && 'a' || 'b'` can be 'a' or 'b'.
    pub fn static_runner_labels(&self, n: &ExprNode) -> Option<Vec<String>> {
        let labels = self.runner_labels(n, 0)?;
        if labels.is_empty() || labels.len() > MAX_RUNNER_LABELS {
            return None;
        }
        Some(labels)
    }

    fn runner_labels(&self, n: &ExprNode, depth: usize) -> Option<Vec<String>> {
        if depth > MAX_RUNNER_DEPTH {
            return None;
        }
        match n {
            ExprNode::String { value, .. } => return Some(vec![value.clone()]),
            // `a && b` is b, or a when a is false-ish, which is never a label. `a || b` is a, or b when a is false-ish
            ExprNode::LogicalOp { kind, left, right } => {
                return match kind {
                    LogicalOpKind::And => self.runner_labels(right, depth + 1),
                    LogicalOpKind::Or => {
                        let mut l = self.runner_labels(left, depth + 1)?;
                        l.extend(self.runner_labels(right, depth + 1)?);
                        Some(l)
                    }
                };
            }
            // a truth value is a condition, not a label
            ExprNode::CompareOp { .. } | ExprNode::NotOp { .. } | ExprNode::Bool { .. } | ExprNode::Null { .. } => {
                return Some(Vec::new());
            }
            ExprNode::FuncCall { callee, args, .. } => {
                return match go_to_lower(callee).as_str() {
                    "contains" | "startswith" | "endswith" => Some(Vec::new()),
                    "fromjson" => {
                        if args.len() != 1 {
                            return None;
                        }
                        let texts = self.runner_labels(&args[0], depth + 1)?;
                        if texts.is_empty() {
                            return None;
                        }
                        let mut out = Vec::new();
                        for t in texts {
                            out.extend(labels_of_json(&t)?);
                        }
                        Some(out)
                    }
                    _ => None,
                };
            }
            _ => {}
        }
        let (chain, dynamic, ok) = chain_of(n);
        if !ok || !dynamic.is_empty() || chain.len() < 2 {
            return None;
        }
        match chain[0].as_str() {
            "matrix" => self.matrix_labels(&chain[1..]),
            "inputs" if chain.len() == 2 => self.input_labels(&chain[1], depth),
            _ => None,
        }
    }

    /// `matrixLabels`: the labels that the matrix of the job has for `matrix.<path>`: every value of the row and of the
    /// include entries, a list of labels counting as its labels.
    fn matrix_labels(&self, path: &[String]) -> Option<Vec<String>> {
        let m = self.job?.strategy.as_ref()?.matrix.as_ref()?;
        if m.expression.is_some() {
            return None;
        }
        if path.len() != 1 {
            return None; // the key of an object value (`matrix.target.os`) is read by matrixImages
        }
        let prop = &path[0];
        let mut out = Vec::new();
        let mut found = false;
        for (name, row) in m.rows.iter().flatten() {
            if !go_equal_fold(name, prop) {
                continue;
            }
            found = true;
            if row.expression.is_some() {
                return None;
            }
            for v in &row.values {
                out.extend(labels_of_raw(v)?);
            }
        }
        if let Some(inc) = &m.include {
            if inc.expression.is_some() {
                return None;
            }
            for c in &inc.combinations {
                if c.expression.is_some() {
                    return None;
                }
                for (key, a) in c.assigns.iter().flatten() {
                    if !go_equal_fold(key, prop) {
                        continue;
                    }
                    found = true;
                    out.extend(labels_of_raw(&a.value)?);
                }
            }
        }
        // a property that the matrix does not define has no value to show that the runner is hosted
        found.then_some(out)
    }

    /// `inputLabels`: the labels that every call of a reusable workflow in the repository passes for the input (the
    /// default of the input when a call leaves it out). A caller that takes the value from its own inputs is not
    /// followed.
    fn input_labels(&self, name: &str, depth: usize) -> Option<Vec<String>> {
        let w = self.wf?;
        let input = w.inputs.iter().rfind(|i| go_equal_fold(&i.id, name))?;
        let key = go_to_lower(name);
        let mut out = Vec::new();
        for call in &w.caller_jobs {
            let wc = call.workflow_call.as_ref()?;
            let labels = if let Some(v) = wc.inputs.as_ref().and_then(|m| m.get(&key)) {
                RunnerScope { job: Some(call), wf: None }.string_labels(&v.value, depth + 1)
            } else if let Some(d) = &input.default {
                RunnerScope::default().string_labels(d, depth + 1)
            } else {
                None
            };
            out.extend(labels?);
            if out.len() > MAX_RUNNER_LABELS {
                return None;
            }
        }
        Some(out)
    }

    /// `stringLabels`: the labels that a string can have: its text, or the text and matrix values of the job.
    fn string_labels(&self, s: &Str, depth: usize) -> Option<Vec<String>> {
        if !s.contains_expression() {
            return (!s.value.is_empty()).then(|| vec![s.value.clone()]);
        }
        if let Some(job) = self.job
            && let Some(labels) = matrix_images(job, &s.value)
        {
            return Some(labels);
        }
        if !s.is_expression_assigned() {
            return None;
        }
        let (exprs, ok) = template_exprs(s);
        if !ok || exprs.len() != 1 {
            return None;
        }
        let labels = self.runner_labels(&exprs[0], depth)?;
        (!labels.is_empty()).then_some(labels)
    }
}

/// `labelsOfJSON`: the labels of a text that fromJSON() parses: a string, or a non-empty list of strings.
fn labels_of_json(text: &str) -> Option<Vec<String>> {
    let v = from_json(text).ok()?;
    match &v {
        Value::String(s) => Some(vec![s.clone()]),
        Value::Array(items) => {
            let mut out = Vec::with_capacity(items.len());
            for e in items.iter() {
                match e {
                    Value::String(s) => out.push(s.clone()),
                    _ => return None,
                }
            }
            (!out.is_empty()).then_some(out)
        }
        _ => None,
    }
}

/// `labelsOfRaw`: the labels of a matrix value: a string without an expression, or a list of them at any depth.
fn labels_of_raw(v: &RawYamlValue) -> Option<Vec<String>> {
    match v {
        RawYamlValue::String { value, .. } => (!contains_expression(value)).then(|| vec![value.clone()]),
        RawYamlValue::Array { elems, .. } => {
            let mut out = Vec::new();
            for e in elems {
                out.extend(labels_of_raw(e)?);
            }
            Some(out)
        }
        RawYamlValue::Object { .. } => None,
    }
}
