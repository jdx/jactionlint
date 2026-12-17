//! What the template injection checks share (template_injection.go): which contexts are attacker controlled, how a
//! value flows through `env:`, and how an expansion in a script is classified. The fixes, which move an expansion into
//! an environment variable (`planTemplateInjectionFixes`), are in [`super::fix`]; the helpers they use which do not
//! edit anything ([`simple_ref_text`], [`env_name_for`], [`posix_shell`]) are here.

use std::cell::RefCell;
use std::collections::HashMap;
use std::sync::LazyLock;

use jactionlint_config::Config;
use jactionlint_core::gofmt::{go_equal_fold, go_quote, go_to_lower};
use jactionlint_expr::{
    ExprError, ExprNode, ExprSemanticsChecker, LogicalOpKind, UntrustedInputChecker, builtin_untrusted_inputs,
    normalize_context_name, visit_expr_node,
};
use jactionlint_workflow::ast::{
    Env, EnvVar, Event, ExecRun, Job, RawYamlValue, Step, Workflow, WorkflowCallEventInputType,
    WorkflowDispatchEventInputType, go_space,
};
use regex::Regex;

use crate::rules::triggers_util::config_or_default;
use crate::support::exprs::{ExprSpan, is_expr_ident_char, scan_exprs};

/// `ctxRef`: a reference to a context property in an expression such as `github.event.issue.title`.
#[derive(Debug, Clone)]
pub struct CtxRef<'n> {
    /// The names normalized by `normalize_context_name`. A `*` is an object filter (`github.event.*.body`,
    /// `labels.*.name`). A `[]` is an index which is a number or an expression (`labels[0]`, `labels[matrix.i]`); it
    /// reaches the elements of an array like a filter does, but it is a different way to write the access.
    pub path: Vec<String>,
    /// The root of the reference.
    pub node: &'n ExprNode,
}

impl CtxRef<'_> {
    /// `String`: the path joined. An index shows as `*` like a filter does, which is how the untrusted inputs are
    /// listed.
    pub fn string(&self) -> String {
        self.path.join(".").replace("[]", "*")
    }

    /// `Display`: the reference as it is written in the expression when it is a plain property access, so that
    /// messages keep the case of names. Otherwise the lower case path.
    pub fn display(&self, src: &str) -> String {
        let off = self.node.token().offset;
        let b = src.as_bytes();
        if off < b.len() {
            let mut end = off;
            while end < b.len() && is_expr_ident_char(b[end]) {
                end += 1;
            }
            let t = &src[off..end];
            if go_equal_fold(t, &self.string()) {
                return t.to_string();
            }
        }
        self.string()
    }
}

/// `exprContextRefs`: the context properties whose value can flow into the result of the expression. Properties
/// which are only compared or tested (contains, ==, !) do not count since the result is then a boolean.
pub fn expr_context_refs(n: &ExprNode) -> Vec<CtxRef<'_>> {
    match n {
        ExprNode::Variable { name, .. } => vec![CtxRef { path: vec![normalize_context_name(name)], node: n }],
        ExprNode::ObjectDeref { receiver, property } => {
            append_seg(expr_context_refs(receiver), &normalize_context_name(property))
        }
        ExprNode::ArrayDeref { receiver } => append_seg(expr_context_refs(receiver), "*"),
        ExprNode::IndexAccess { operand, index } => {
            let seg = match index.as_ref() {
                ExprNode::String { value, .. } => normalize_context_name(value),
                _ => "[]".to_string(),
            };
            append_seg(expr_context_refs(operand), &seg)
        }
        ExprNode::LogicalOp { kind, left, right } => {
            if *kind == LogicalOpKind::And {
                // The left operand is the result only when it is falsy, which is an empty string, "false" or "0".
                return expr_context_refs(right);
            }
            let mut v = expr_context_refs(left);
            v.extend(expr_context_refs(right));
            v
        }
        ExprNode::FuncCall { callee, args, .. } => {
            match go_to_lower(callee).as_str() {
                "contains" | "startswith" | "endswith" | "hashfiles" | "success" | "failure" | "always"
                | "cancelled" => return Vec::new(),
                _ => {}
            }
            args.iter().flat_map(expr_context_refs).collect()
        }
        _ => Vec::new(),
    }
}

/// `chainRefs`: every property access of the expression wherever it is, including the ones whose value never
/// reaches the result.
pub fn chain_refs(n: &ExprNode) -> Vec<CtxRef<'_>> {
    match n {
        ExprNode::Variable { .. }
        | ExprNode::ObjectDeref { .. }
        | ExprNode::ArrayDeref { .. }
        | ExprNode::IndexAccess { .. } => expr_context_refs(n),
        ExprNode::NotOp { operand, .. } => chain_refs(operand),
        ExprNode::CompareOp { left, right, .. } | ExprNode::LogicalOp { left, right, .. } => {
            let mut v = chain_refs(left);
            v.extend(chain_refs(right));
            v
        }
        ExprNode::FuncCall { args, .. } => args.iter().flat_map(chain_refs).collect(),
        _ => Vec::new(),
    }
}

fn append_seg<'n>(mut refs: Vec<CtxRef<'n>>, seg: &str) -> Vec<CtxRef<'n>> {
    for r in refs.iter_mut() {
        r.path.push(seg.to_string());
    }
    refs
}

/// `untrustedMatch`: how a property relates to the known attacker controlled properties.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum UntrustedMatch {
    None,
    /// An attacker controlled property itself, e.g. `github.event.issue.title`.
    Leaf,
    /// An object which has attacker controlled properties, e.g. `github.event.issue`.
    Subtree,
}

/// `matchUntrusted`: looks the path up in the built-in untrusted inputs. For a subtree it also returns one of the
/// attacker controlled properties below it. v2 expands a `*` in the random order of a Go map, so the leaf it names
/// after a filter can differ between runs; the port expands in the order of the names.
pub fn match_untrusted<S: AsRef<str>>(path: &[S]) -> (UntrustedMatch, String) {
    let Some(first) = path.first() else { return (UntrustedMatch::None, String::new()) };
    let roots = builtin_untrusted_inputs();
    let Some(root) = roots.root(first.as_ref()) else { return (UntrustedMatch::None, String::new()) };
    let mut cur = vec![root];
    for seg in &path[1..] {
        let seg = seg.as_ref();
        let mut next = Vec::new();
        for &m in &cur {
            if let Some(c) = roots.find_object_prop(m, seg) {
                next.push(c);
            } else if seg == "[]" {
                // An index reaches the elements of an array, which the table has as "*"
                if let Some(c) = roots.find_array_elem(m) {
                    next.push(c);
                }
            } else if seg == "*" {
                next.extend(roots.children(m).unwrap_or_default());
            }
        }
        cur = next;
        if cur.is_empty() {
            return (UntrustedMatch::None, String::new());
        }
    }
    for &m in &cur {
        if roots.children(m).is_none() {
            return (UntrustedMatch::Leaf, roots.path(m));
        }
    }
    let mut leaves: Vec<String> = cur.iter().map(|&m| first_untrusted_leaf(m)).collect();
    leaves.sort();
    (UntrustedMatch::Subtree, leaves.swap_remove(0))
}

fn first_untrusted_leaf(mut m: usize) -> String {
    let roots = builtin_untrusted_inputs();
    while let Some(c) = roots.children(m) {
        // the children are sorted by name
        m = c[0];
    }
    roots.path(m)
}

/// `fixedGithubProps`: the properties of the github context which an attacker cannot make dangerous: numbers, SHAs,
/// names GitHub validates and values which the workflow author sets.
const FIXED_GITHUB_PROPS: &[&str] = &[
    "action",
    "action_path",
    "action_ref",
    "action_repository",
    "action_status",
    "actor",
    "actor_id",
    "api_url",
    "event_name",
    "graphql_url",
    "job",
    "path",
    "ref_protected",
    "ref_type",
    "repository",
    "repository_id",
    "repository_owner",
    "repository_owner_id",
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
    "env",
    "output",
    "state",
    "step_summary",
];

/// `fixedEventLeaves`: the last names of github.event properties which hold numbers, IDs, SHAs, URLs built by GitHub
/// and account or repository names, which GitHub restricts to safe characters.
const FIXED_EVENT_LEAVES: &[&str] = &[
    "number",
    "id",
    "node_id",
    "sha",
    "html_url",
    "login",
    "full_name",
    "created_at",
    "updated_at",
    "merged",
    "draft",
    "run_number",
    "run_attempt",
];

/// `isFixedRef`: the expansion of the property is never attacker controlled text.
pub fn is_fixed_ref<S: AsRef<str>>(path: &[S]) -> bool {
    let p = |i: usize| path[i].as_ref();
    match p(0) {
        "runner" | "strategy" | "job" | "secrets" | "vars" => true, // vars are set by the people who can change the workflow
        "github" => {
            if path.len() < 2 {
                return false;
            }
            if p(1) == "event" {
                if path.len() < 3 {
                    return false;
                }
                if p(2) == "inputs" || p(2) == "client_payload" {
                    return false; // typed by whoever starts the run or sends the dispatch, whatever the name is
                }
                return FIXED_EVENT_LEAVES.contains(&p(path.len() - 1))
                    || (p(2) == "repository" && path.len() == 4 && p(3) == "name");
            }
            FIXED_GITHUB_PROPS.contains(&p(1))
        }
        "needs" => path.len() == 3 && p(2) == "result",
        "steps" => path.len() == 3 && (p(2) == "outcome" || p(2) == "conclusion"),
        _ => false,
    }
}

/// `knownContexts`.
pub const KNOWN_CONTEXTS: &[&str] =
    &["github", "env", "vars", "job", "jobs", "steps", "runner", "secrets", "strategy", "matrix", "needs", "inputs"];

pub fn is_known_context(name: &str) -> bool {
    KNOWN_CONTEXTS.contains(&name)
}

/// `tiContext`: where a step is, which decides how `env:` values are looked up.
#[derive(Clone, Copy, Default)]
pub struct TiContext<'a> {
    pub wf: Option<&'a Workflow>,
    pub job: Option<&'a Job>,
    pub step: Option<&'a Step>,
    /// The free text of outsiders which the table of attacker controlled properties lacks counts in the sinks, which
    /// is when the configuration reports it in scripts ([`ti_enabled`] of [`TiTier::Input`]).
    pub outsider_text: bool,
    /// Remembers `matrix_is_literal` for the job, which looks at every combination of the matrix. Without it the
    /// answer is worked out each time.
    pub matrix: Option<&'a RefCell<HashMap<String, bool>>>,
}

fn lower_all<S: AsRef<str>>(path: &[S]) -> Vec<String> {
    path.iter().map(|s| go_to_lower(s.as_ref())).collect()
}

fn env_vars(e: Option<&Env>) -> Option<&indexmap::IndexMap<String, EnvVar>> {
    e?.vars.as_ref()
}

impl<'a> TiContext<'a> {
    /// `isTrustedRef`: the property holds a value that an attacker cannot choose: the properties [`is_fixed_ref`]
    /// knows, the values of a matrix which are all literals, inputs which are not free text, and environment
    /// variables which are set to a literal.
    pub fn is_trusted_ref(&self, path: &[String]) -> bool {
        if is_fixed_ref(path) {
            return true;
        }
        match path[0].as_str() {
            "matrix" => path.len() == 2 && self.matrix_is_literal(&path[1]),
            "inputs" => path.len() == 2 && self.input_is_not_text(&path[1]),
            "github" => {
                path.len() == 4 && path[1] == "event" && path[2] == "inputs" && self.input_is_not_text(&path[3])
            }
            "env" => {
                if path.len() != 2 {
                    return false;
                }
                self.lookup_env(&path[1]).is_some_and(|v| !v.value.contains_expression())
            }
            _ => false,
        }
    }

    /// `externalText`: what kind of value the property is when it is free text chosen by someone outside of the
    /// workflow file, and `None` when it is not. It does not know the case of the properties which the table of
    /// attacker controlled properties covers.
    pub fn external_text<S: AsRef<str>>(&self, path: &[S]) -> Option<&'static str> {
        // Names of contexts and properties are case insensitive
        let path = lower_all(path);
        match path[0].as_str() {
            "inputs" => {
                if path.len() == 2 && self.input_is_not_text(&path[1]) {
                    return None;
                }
                if path.len() == 1 && !self.inputs_hold_text() {
                    return None;
                }
                Some("an input chosen by whoever runs this")
            }
            "github" => {
                if path.len() < 2 {
                    return None;
                }
                match path[1].as_str() {
                    "ref_name" | "base_ref" => Some("a branch or tag name"),
                    "event" => {
                        if path.len() < 3 {
                            return None;
                        }
                        match path[2].as_str() {
                            "inputs" => {
                                if path.len() == 4 && self.input_is_not_text(&path[3]) {
                                    return None;
                                }
                                if path.len() == 3 && !self.inputs_hold_text() {
                                    return None;
                                }
                                Some("an input chosen by whoever runs this")
                            }
                            "client_payload" => Some("the payload of a repository_dispatch event"),
                            "release" => {
                                if path.len() >= 4 {
                                    match path[3].as_str() {
                                        "tag_name" | "name" | "body" | "target_commitish" => {
                                            return Some("the name or text of a release");
                                        }
                                        "assets" => {
                                            let last = path[path.len() - 1].as_str();
                                            if last == "name" || last == "label" {
                                                return Some("the name of a release asset");
                                            }
                                        }
                                        _ => {}
                                    }
                                }
                                None
                            }
                            "pull_request" => {
                                if path.len() == 5 && path[3] == "base" && path[4] == "ref" {
                                    return Some("a branch name");
                                }
                                self.outsider_event_text(&path)
                            }
                            _ => self.outsider_event_text(&path),
                        }
                    }
                    _ => None,
                }
            }
            _ => None,
        }
    }

    /// `outsiderEventText`: what kind of value the property of github.event is when it is free text which a person
    /// outside of the workflow types, and `None` when it is not. It covers the properties which the table of
    /// attacker controlled properties lacks, so the correctness profile (what actionlint reports) does not know them.
    /// The path is in lower case.
    pub fn outsider_event_text<S: AsRef<str>>(&self, path: &[S]) -> Option<&'static str> {
        let p = |i: usize| path[i].as_ref();
        if path.len() < 4 || p(0) != "github" || p(1) != "event" {
            return None;
        }
        let is_elem = |s: &str| s == "*" || s == "[]";
        let rest = path[3..].iter().map(|s| s.as_ref()).collect::<Vec<_>>().join(".");
        match p(2) {
            "pull_request" => {
                if rest == "head.repo.homepage" {
                    return Some("the website of the repository which the pull request comes from");
                }
            }
            "changes" => {
                // The previous values of an edited issue or pull request: text which its author typed before.
                match rest.as_str() {
                    "title.from" => return Some("the previous title of an edited issue or pull request"),
                    "body.from" => return Some("the previous text of an edited issue or pull request"),
                    "base.ref.from" => return Some("a branch name"),
                    _ => {}
                }
            }
            "pages" => {
                // A gollum event: the pages of a wiki, which anyone who may edit the wiki names.
                if path.len() == 5 && is_elem(p(3)) && p(4) == "title" {
                    return Some("the title of a wiki page");
                }
            }
            "merge_group" => {
                // The commit of a merge queue has the title and the text of the pull requests.
                match rest.as_str() {
                    "head_commit.message" => return Some("the message of a merge queue commit"),
                    "head_commit.author.name" => return Some("the name of the author of a merge queue commit"),
                    _ => {}
                }
            }
            "workflow_run" | "workflow" => {
                // The path of the workflow file which started a workflow_run is a name which the author of a pull
                // request from a fork chooses: the file may be new in the pull request. github.event.workflow is also
                // the workflow of a workflow_dispatch event, which only someone with write access starts.
                if !self.has_trigger(&["workflow_run"]) {
                    return None;
                }
                if rest == "path"
                    || (p(2) == "workflow_run"
                        && path.len() == 6
                        && p(3) == "referenced_workflows"
                        && is_elem(p(4))
                        && p(5) == "path")
                {
                    return Some("the path of the workflow file that started this run");
                }
            }
            _ => {}
        }
        None
    }

    /// `hasTrigger`: the workflow, or for a reusable workflow or an action one of the workflows which call it, is
    /// started by one of the events.
    pub fn has_trigger(&self, events: &[&str]) -> bool {
        let Some(wf) = self.wf else { return false };
        // The events of the workflows which call a reusable workflow count (github.event is the one of the caller)
        let (evs, _) = wf.actor_events();
        evs.iter().any(|e| matches!(e, Event::Webhook(w) if events.contains(&w.hook.value.as_str())))
    }

    /// `matrixIsLiteral`: every value of the matrix variable is written in the workflow.
    pub fn matrix_is_literal(&self, name: &str) -> bool {
        if let Some(m) = self.matrix {
            if let Some(v) = m.borrow().get(name) {
                return *v;
            }
            let v = self.matrix_is_literal_uncached(name);
            m.borrow_mut().insert(name.to_string(), v);
            return v;
        }
        self.matrix_is_literal_uncached(name)
    }

    fn matrix_is_literal_uncached(&self, name: &str) -> bool {
        let Some(m) = self.job.and_then(|j| j.strategy.as_ref()).and_then(|s| s.matrix.as_ref()) else {
            return false;
        };
        if m.expression.is_some() {
            return false;
        }
        let literal = |v: &RawYamlValue| matches!(v, RawYamlValue::String { value, .. } if !value.contains("${{"));
        let mut found = false;
        if let Some(row) = m.rows.as_ref().and_then(|r| r.get(name)) {
            if row.expression.is_some() {
                return false;
            }
            if !row.values.iter().all(literal) {
                return false;
            }
            found = true;
        }
        if let Some(inc) = &m.include {
            if inc.expression.is_some() {
                return false;
            }
            for comb in &inc.combinations {
                if comb.expression.is_some() {
                    return false;
                }
                if let Some(a) = comb.assigns.as_ref().and_then(|a| a.get(name)) {
                    if !literal(&a.value) {
                        return false;
                    }
                    found = true;
                }
            }
        }
        found
    }

    /// `inputIsNotText`: the input of the workflow is a boolean, a number, a choice or an environment, whose values
    /// an attacker cannot make into code. An undeclared input is text.
    pub fn input_is_not_text(&self, name: &str) -> bool {
        let Some(wf) = self.wf else { return false };
        let mut found = false;
        for e in wf.on.iter().flatten() {
            match e {
                Event::WorkflowDispatch(e) => {
                    if let Some(input) = e.inputs.as_ref().and_then(|i| i.get(&go_to_lower(name))) {
                        match input.ty {
                            WorkflowDispatchEventInputType::Number
                            | WorkflowDispatchEventInputType::Boolean
                            | WorkflowDispatchEventInputType::Choice
                            | WorkflowDispatchEventInputType::Environment => found = true,
                            _ => return false,
                        }
                    }
                }
                Event::WorkflowCall(e) => {
                    for input in e.inputs.iter().flatten() {
                        if go_equal_fold(&input.id, name) {
                            if input.ty != WorkflowCallEventInputType::Boolean
                                && input.ty != WorkflowCallEventInputType::Number
                            {
                                return false;
                            }
                            found = true;
                        }
                    }
                }
                _ => {}
            }
        }
        found
    }

    /// `inputsHoldText`: the whole inputs object can hold free text: an input of the workflow which is not a boolean,
    /// a number, a choice or an environment, or any input of a composite action. A workflow or an action which
    /// declares no input at all has no text in it.
    pub fn inputs_hold_text(&self) -> bool {
        let Some(wf) = self.wf else { return true };
        if let Some(a) = &wf.action {
            return !a.inputs.is_empty();
        }
        for e in wf.on.iter().flatten() {
            match e {
                Event::WorkflowDispatch(e) => {
                    for input in e.inputs.iter().flat_map(|i| i.values()) {
                        match input.ty {
                            WorkflowDispatchEventInputType::Number
                            | WorkflowDispatchEventInputType::Boolean
                            | WorkflowDispatchEventInputType::Choice
                            | WorkflowDispatchEventInputType::Environment => {}
                            _ => return true,
                        }
                    }
                }
                Event::WorkflowCall(e) => {
                    for input in e.inputs.iter().flatten() {
                        if input.ty != WorkflowCallEventInputType::Boolean
                            && input.ty != WorkflowCallEventInputType::Number
                        {
                            return true;
                        }
                    }
                }
                _ => {}
            }
        }
        false
    }

    /// `lookupEnv`: the definition of an environment variable for the step: the step, the job, then the workflow.
    /// Names are case-insensitive.
    pub fn lookup_env(&self, name: &str) -> Option<&'a EnvVar> {
        let name = go_to_lower(name);
        let step = self.step.expect("lookup_env needs a step");
        for e in [step.env.as_ref(), self.job.and_then(|j| j.env.as_ref()), self.wf.and_then(|w| w.env.as_ref())] {
            if let Some(v) = env_vars(e).and_then(|v| v.get(&name)) {
                return Some(v);
            }
        }
        None
    }

    /// `envTaint`: an attacker controlled property which the environment variable is set from.
    pub fn env_taint(&self, name: &str, depth: usize) -> Option<String> {
        if depth > 4 {
            return None;
        }
        let v = self.lookup_env(name)?;
        for sp in scan_exprs(&v.value) {
            for r in expr_context_refs(&sp.node) {
                let (m, leaf) = match_untrusted(&r.path);
                if m != UntrustedMatch::None {
                    return Some(leaf);
                }
                if r.path[0] == "env"
                    && r.path.len() == 2
                    && let Some(t) = self.env_taint(&r.path[1], depth + 1)
                {
                    return Some(t);
                }
            }
        }
        None
    }

    /// `envOutsiderText`: what kind of text of an outsider (see [`TiContext::outsider_event_text`]) the environment
    /// variable is set from. Unlike [`TiContext::env_taint`] it does not read the table of attacker controlled
    /// properties, so the correctness profile does not change.
    pub fn env_outsider_text(&self, name: &str, depth: usize) -> Option<String> {
        if depth > 4 {
            return None;
        }
        let v = self.lookup_env(name)?;
        for sp in scan_exprs(&v.value) {
            for r in expr_context_refs(&sp.node) {
                if self.outsider_event_text(&r.path).is_some() {
                    return Some(r.string());
                }
                if r.path[0] == "env"
                    && r.path.len() == 2
                    && let Some(k) = self.env_outsider_text(&r.path[1], depth + 1)
                {
                    return Some(k);
                }
            }
        }
        None
    }

    /// `envExternalText`: what kind of free text from outside the workflow file the environment variable is set from
    /// (see [`TiContext::external_text`]). Putting such a value in env: and interpolating it with `${{ env.X }}` is as
    /// much an injection as interpolating it directly.
    pub fn env_external_text(&self, name: &str, depth: usize) -> Option<&'static str> {
        if depth > 4 {
            return None;
        }
        let v = self.lookup_env(name)?;
        for sp in scan_exprs(&v.value) {
            for r in expr_context_refs(&sp.node) {
                if let Some(k) = self.external_text(&r.path) {
                    return Some(k);
                }
                if go_equal_fold(&r.path[0], "env")
                    && r.path.len() == 2
                    && let Some(k) = self.env_external_text(&r.path[1], depth + 1)
                {
                    return Some(k);
                }
            }
        }
        None
    }

    /// `classify`: which finding an expression in a script is.
    pub fn classify<'n>(&self, sp: &'n ExprSpan) -> TiClass<'n> {
        if !untrusted_errs(&sp.node).is_empty() {
            return TiClass { tier: TiTier::Direct, r: None, source: String::new() };
        }
        // an unknown context is an error of the expression rule
        let refs: Vec<CtxRef<'n>> =
            expr_context_refs(&sp.node).into_iter().filter(|r| is_known_context(&r.path[0])).collect();
        for r in &refs {
            match match_untrusted(&r.path) {
                // A filter or an index on the way (labels.*.name, labels[0].name) still ends in an attacker
                // controlled leaf. The Ref is kept: a reference is dropped only when it is known to be trusted.
                (UntrustedMatch::Leaf, _) => {
                    return TiClass { tier: TiTier::Direct, r: Some(r.clone()), source: String::new() };
                }
                (UntrustedMatch::Subtree, leaf) => {
                    return TiClass { tier: TiTier::Subtree, r: Some(r.clone()), source: leaf };
                }
                _ => {}
            }
        }
        for r in &refs {
            if r.path[0] == "env"
                && r.path.len() == 2
                && let Some(t) = self.env_taint(&r.path[1], 0)
            {
                return TiClass { tier: TiTier::Env, r: Some(r.clone()), source: t };
            }
        }
        for r in &refs {
            if let Some(kind) = self.external_text(&r.path) {
                return TiClass { tier: TiTier::Input, r: Some(r.clone()), source: kind.to_string() };
            }
            if r.path[0] == "env"
                && r.path.len() == 2
                && let Some(kind) = self.env_external_text(&r.path[1], 0)
            {
                return TiClass { tier: TiTier::Input, r: Some(r.clone()), source: format!("set from {kind}") };
            }
        }
        for r in &refs {
            if !self.is_trusted_ref(&r.path) {
                return TiClass { tier: TiTier::Expansion, r: Some(r.clone()), source: String::new() };
            }
        }
        if let Some(r) = refs.first() {
            return TiClass { tier: TiTier::Trusted, r: Some(r.clone()), source: String::new() };
        }
        // A context which is only compared or tested decides the script but cannot become code.
        if let Some(r) = chain_refs(&sp.node).into_iter().find(|r| is_known_context(&r.path[0])) {
            return TiClass { tier: TiTier::Trusted, r: Some(r), source: String::new() };
        }
        // A function with no context at all (hashFiles('**/go.sum'), success()) is not constant either
        if !ExprSemanticsChecker::new(false, None, None).is_constant(&sp.node) {
            let mut call: Option<&'n ExprNode> = None;
            visit_expr_node(&sp.node, |n, _, entering| {
                if entering && call.is_none() && matches!(n, ExprNode::FuncCall { .. }) {
                    call = Some(n);
                }
            });
            if let Some(c @ ExprNode::FuncCall { callee, .. }) = call {
                return TiClass {
                    tier: TiTier::Trusted,
                    r: Some(CtxRef { path: vec![format!("{callee}()")], node: c }),
                    source: String::new(),
                };
            }
        }
        TiClass { tier: TiTier::None, r: None, source: String::new() }
    }
}

/// `untrustedErrs`: the findings of the check for contexts which are known to be attacker controlled. This is the
/// check which the expression rule runs on scripts.
pub fn untrusted_errs(n: &ExprNode) -> Vec<ExprError> {
    let mut c = UntrustedInputChecker::new(builtin_untrusted_inputs().clone());
    c.init();
    visit_expr_node(n, |n, _, entering| {
        if entering {
            c.on_visit_node_enter(n);
        } else {
            c.on_visit_node_leave(n);
        }
    });
    c.on_visit_end();
    c.errs().to_vec()
}

/// `tiTier`: which of the template injection findings an expression is.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum TiTier {
    /// An expression which is not worth a finding.
    None,
    /// An attacker controlled property. The expression rule reports it, unless the class has a reference: the
    /// property was found by [`match_untrusted`] only, which ignores the case.
    Direct,
    /// An object which holds attacker controlled properties, e.g. `toJSON(github.event)`.
    Subtree,
    /// An environment variable which holds an attacker controlled property.
    Env,
    /// A value which whoever starts or calls the workflow, sends the dispatch event, publishes the release or names
    /// the branch chooses (`inputs.*`, `github.event.client_payload.*`, `github.ref_name`). It is free text which
    /// GitHub does not validate, so it is as dangerous in a script as the properties above. The source of the class
    /// says which kind of value it is. Booleans, numbers and choices are never of this tier.
    Input,
    /// Any other expansion into a script whose value is free text.
    Expansion,
    /// An expansion into a script whose value an attacker cannot control, like `github.repository`. It is not a
    /// vulnerability but easy to get wrong when the script changes.
    Trusted,
}

impl TiTier {
    /// `ID`: the rule ID of the finding. [`TiTier::None`] has none. The tiers are one rule: the expansion and the
    /// trusted tier are its pedantic findings.
    pub fn id(self) -> &'static str {
        if self == TiTier::None { "" } else { "template-injection" }
    }

    /// `pedantic`: the tier is one of the pedantic findings, which the option "pedantic" turns on.
    pub fn pedantic(self) -> bool {
        self == TiTier::Expansion || self == TiTier::Trusted
    }

    /// `beyondActionlint`: the tier is a finding which actionlint (the correctness profile) does not make.
    pub fn beyond_actionlint(self) -> bool {
        self == TiTier::Input
    }

    /// `retiredID`: the ID that the findings of the tier had before the audit was one rule.
    pub fn retired_id(self) -> &'static str {
        match self {
            TiTier::Expansion => "template-injection-expansion",
            TiTier::Trusted => "template-injection-trusted",
            _ => "",
        }
    }
}

/// `tiClass`.
#[derive(Debug, Clone)]
pub struct TiClass<'n> {
    pub tier: TiTier,
    /// The reference which decided the tier.
    pub r: Option<CtxRef<'n>>,
    /// The attacker controlled property for [`TiTier::Subtree`] and [`TiTier::Env`], the kind of value for
    /// [`TiTier::Input`].
    pub source: String,
}

/// `tiEnabled`: the configuration reports the findings of the tier.
pub fn ti_enabled(cfg: Option<&Config>, t: TiTier) -> bool {
    let cfg = config_or_default(cfg);
    let id = t.id();
    if id.is_empty() || !cfg.rule_enabled(id) {
        return false;
    }
    if t.beyond_actionlint()
        && !cfg.effective_profile().includes(jactionlint_config::registry::Profile::Default)
        && !cfg.rule_configured(id)
    {
        return false; // the correctness profile is what actionlint reports
    }
    !t.pedantic() || cfg.audit_pedantic(id)
}

// --- the helpers of the fixes ----------------------------------------------------------------------------------

static SIMPLE_REF_RE: LazyLock<Regex> =
    LazyLock::new(|| Regex::new(r"^[A-Za-z_][A-Za-z0-9_-]*(\.[A-Za-z0-9_-]+)*$").unwrap());
static ENV_NAME_CLEAN: LazyLock<Regex> = LazyLock::new(|| Regex::new(r"[^A-Z0-9_]+").unwrap());

/// `simpleRefText`: the dotted path of an expression which is nothing but a property access such as
/// `github.event.issue.title`, and its text. `None` for anything else.
pub fn simple_ref_text(sp: &ExprSpan) -> Option<(Vec<String>, String)> {
    let text = sp.src.trim_matches(go_space);
    if !SIMPLE_REF_RE.is_match(text) {
        return None;
    }
    let mut n = &sp.node;
    let mut path = Vec::new();
    loop {
        match n {
            ExprNode::ObjectDeref { receiver, property } => {
                path.push(go_to_lower(property));
                n = receiver;
            }
            ExprNode::Variable { name, .. } => {
                path.push(go_to_lower(name));
                break;
            }
            _ => return None,
        }
    }
    path.reverse();
    if go_to_lower(text) != path.join(".") {
        return None;
    }
    match path[0].as_str() {
        "github" | "inputs" | "matrix" | "needs" | "steps" | "env" | "vars" | "runner" | "secrets" | "job"
        | "strategy" => Some((path, text.to_string())),
        _ => None,
    }
}

const RESERVED_ENV_NAMES: &[&str] = &[
    "PATH",
    "HOME",
    "PWD",
    "OLDPWD",
    "SHELL",
    "USER",
    "CI",
    "IFS",
    "LD_PRELOAD",
    "LD_LIBRARY_PATH",
    "NODE_OPTIONS",
    "BASH_ENV",
    "ENV",
    "TMPDIR",
    "LANG",
    "TERM",
    "SHLVL",
    "UID",
    "EUID",
    "PS1",
    "HOSTNAME",
    "RANDOM",
    "SECONDS",
    "LINENO",
    "OPTIND",
    "PPID",
];

/// `strings.ToUpper` as far as the names of environment variables need it: the letters which become ASCII letters.
/// Every other character is not in `[A-Z0-9_]` either way and is replaced.
fn upper_for_env(s: &str) -> String {
    s.chars()
        .map(|c| match c {
            'ı' => 'I',
            'ſ' => 'S',
            c => c.to_ascii_uppercase(),
        })
        .collect()
}

/// `envNameFor`: the name of the environment variable which holds the expression. The name comes from the last names
/// of the path, e.g. `github.event.issue.title` is `ISSUE_TITLE`.
pub fn env_name_for<S: AsRef<str>>(path: &[S]) -> String {
    let mut segs: Vec<&str> = path.iter().map(|s| s.as_ref()).collect();
    if segs.first() == Some(&"github") {
        segs.remove(0);
    }
    if segs.first() == Some(&"event") {
        segs.remove(0);
    }
    let mut keep: Vec<&str> = segs.into_iter().filter(|s| *s != "outputs").collect();
    if keep.len() > 4 {
        keep = keep.split_off(keep.len() - 4);
    }
    let name = ENV_NAME_CLEAN.replace_all(&upper_for_env(&keep.join("_")), "_").to_string();
    let mut name = name.trim_matches('_').to_string();
    if name.is_empty() {
        name = "VALUE".to_string();
    }
    if name.as_bytes()[0].is_ascii_digit() {
        name = format!("_{name}");
    }
    for p in ["GITHUB_", "RUNNER_", "ACTIONS_", "INPUT_"] {
        if name.starts_with(p) {
            return format!("EXPR_{name}");
        }
    }
    if RESERVED_ENV_NAMES.contains(&name.as_str()) {
        return format!("EXPR_{name}");
    }
    name
}

/// `path.Base` of Go for the slash separated paths of a shell.
fn path_base(p: &str) -> &str {
    if p.is_empty() {
        return ".";
    }
    let t = p.trim_end_matches('/');
    if t.is_empty() {
        return "/";
    }
    match t.rfind('/') {
        Some(i) => &t[i + 1..],
        None => t,
    }
}

fn go_fields(s: &str) -> Vec<&str> {
    s.split(go_space).filter(|w| !w.is_empty()).collect()
}

/// `posixShell`: the run: script of the step is run by bash or sh, which is what the fixes know how to write. It uses
/// the shell of the step, then the defaults of the job and the workflow, then the shell of the runner, which it knows
/// for the usual runner labels only. When it is not, the text says what stands in the way.
pub fn posix_shell(wf: Option<&Workflow>, job: Option<&Job>, run: &ExecRun) -> Result<(), String> {
    fn default_shell(d: Option<&jactionlint_workflow::ast::Defaults>) -> Option<&jactionlint_workflow::ast::Str> {
        d?.run.as_ref()?.shell.as_ref()
    }
    let shell = run
        .shell
        .as_ref()
        .or_else(|| default_shell(job.and_then(|j| j.defaults.as_ref())))
        .or_else(|| default_shell(wf.and_then(|w| w.defaults.as_ref())));
    if let Some(shell) = shell {
        if posix_shell_template(&shell.value) {
            return Ok(());
        }
        let words = go_fields(&shell.value);
        if shell.contains_expression() {
            return Err("the shell is set by an expression, so it is not known which shell runs the script".into());
        }
        if !words.is_empty() && posix_shell_name(words[0]) {
            return Err(format!(
                "the shell {} is bash or sh with options or a template that the fix does not understand",
                go_quote(&shell.value)
            ));
        }
        return Err(format!(
            "the script runs with the shell {}, and the fix handles bash and sh only",
            go_quote(&shell.value)
        ));
    }
    let runs_on = job.and_then(|j| j.runs_on.as_ref());
    const BY_EXPRESSION: &str = "the shell of the script is not known: the runner is chosen by an expression, so the default shell is not known";
    if runs_on.is_some_and(|r| r.labels_expr.is_some()) {
        return Err(BY_EXPRESSION.into());
    }
    let labels = runs_on.and_then(|r| r.labels.as_deref()).unwrap_or_default();
    if labels.is_empty() {
        return Err("the shell of the script is not known: the runner is not written as a list of labels, so the default shell is not known".into());
    }
    let mut unix = false;
    for l in labels {
        if l.contains_expression() {
            return Err(BY_EXPRESSION.into());
        }
        let v = go_to_lower(&l.value);
        if v.contains("windows") {
            return Err(
                "the script runs on Windows, whose default shell is PowerShell, and the fix handles bash and sh only"
                    .into(),
            );
        }
        if v.contains("ubuntu") || v.contains("linux") || v.contains("macos") {
            unix = true;
        }
    }
    if !unix {
        return Err("the shell of the script is not known: the runner label (a self-hosted or custom runner) does not say which operating system it is, so the default shell is not known".into());
    }
    Ok(())
}

fn posix_shell_name(word: &str) -> bool {
    matches!(go_to_lower(path_base(word)).as_str(), "bash" | "sh" | "dash" | "zsh")
}

static SHELL_TEMPLATE_WORD_RE: LazyLock<Regex> = LazyLock::new(|| Regex::new(r"^[A-Za-z0-9_.+-]+$").unwrap());

/// `posixShellTemplate`: the value of "shell:" runs the script with a POSIX shell the fixes can write for: bash, sh,
/// dash or zsh, alone or with plain options and the "{0}" placeholder for the script file, like "bash {0}" or "bash
/// --noprofile --norc -eo pipefail {0}". A word with quotes, variables or operators, or a placeholder anywhere else
/// than the end, is not understood.
pub fn posix_shell_template(value: &str) -> bool {
    let words = go_fields(value);
    if words.is_empty() || !posix_shell_name(words[0]) {
        return false;
    }
    for (i, w) in words[1..].iter().enumerate() {
        if *w == "{0}" {
            if i != words.len() - 2 {
                return false;
            }
            continue;
        }
        if !SHELL_TEMPLATE_WORD_RE.is_match(w) {
            return false;
        }
    }
    true
}
