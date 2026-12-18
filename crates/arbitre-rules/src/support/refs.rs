//! The context references of expressions and the evaluation of conditions in a scenario (rule_batch_h_helpers.go),
//! which the concurrency, gate job, untrusted code and dead code rules share. They read the syntax tree of the
//! expressions instead of matching text, so that quoting, aliases and white space in the YAML do not matter.

use arbitre_core::gofmt::{go_equal_fold, go_to_lower};
use arbitre_expr::{CompareOpKind, ExprLexer, ExprNode, ExprParser, LogicalOpKind, visit_expr_node};
use arbitre_workflow::ast::{Bool, Event, Job, Str, WebhookEvent, Workflow};

use super::exprs::{cond_expr, template_exprs};
use super::posture::flatten_steps;
use super::walk::{walk_job_strings, walk_workflow_strings};

/// The node which contains a reference (`exprRef.parent`). Go keeps the node; the rules only look into a
/// comparison, so the port keeps what they read of it.
#[derive(Debug, Clone, PartialEq)]
pub enum RefParent {
    /// The reference is an operand of a comparison. `other` is the other operand (`c.Right`, or `c.Left` when the
    /// reference is `c.Right`).
    Compare { kind: CompareOpKind, other: ExprNode },
    /// Any other node.
    Other,
}

/// A reference to a context in an expression, such as `needs.build.outputs.version` (`exprRef`).
#[derive(Debug, Clone, PartialEq)]
pub struct ExprRef {
    /// The lower-case segments of the reference. A segment is "*" for an array filter (`needs.*.result`), an array
    /// index or an index that is not a string literal (`needs[matrix.job]`).
    pub chain: Vec<String>,
    /// The outermost node of the reference.
    pub node: ExprNode,
    /// The node that contains it. `None` when the reference is the whole expression.
    pub parent: Option<RefParent>,
    /// A `!` is applied to an expression that contains the reference.
    pub negated: bool,
}

impl std::fmt::Display for ExprRef {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str(&self.chain.join("."))
    }
}

/// `chainOf`: the segments of a context reference and the expressions that compute dynamic indexes in it. The
/// boolean is false when the chain does not start with a context (e.g. `fromJSON(x).y`).
pub fn chain_of(n: &ExprNode) -> (Vec<String>, Vec<&ExprNode>, bool) {
    match n {
        ExprNode::Variable { name, .. } => (vec![go_to_lower(name)], Vec::new(), true),
        ExprNode::ObjectDeref { receiver, property } => {
            let (mut c, d, ok) = chain_of(receiver);
            if !ok {
                return (Vec::new(), d, false);
            }
            c.push(go_to_lower(property));
            (c, d, true)
        }
        ExprNode::ArrayDeref { receiver } => {
            let (mut c, d, ok) = chain_of(receiver);
            if !ok {
                return (Vec::new(), d, false);
            }
            c.push("*".to_string());
            (c, d, true)
        }
        ExprNode::IndexAccess { operand, index } => {
            let (mut c, mut d, ok) = chain_of(operand);
            if !ok {
                d.push(index);
                return (Vec::new(), d, false);
            }
            if let ExprNode::String { value, .. } = index.as_ref() {
                c.push(go_to_lower(value));
                return (c, d, true);
            }
            c.push("*".to_string());
            d.push(index);
            (c, d, true)
        }
        _ => (Vec::new(), Vec::new(), false),
    }
}

fn parent_of(parent: Option<&ExprNode>, n: &ExprNode) -> Option<RefParent> {
    match parent? {
        ExprNode::CompareOp { kind, left, right } => {
            let other = if std::ptr::eq(right.as_ref(), n) { left } else { right };
            Some(RefParent::Compare { kind: *kind, other: other.as_ref().clone() })
        }
        _ => Some(RefParent::Other),
    }
}

/// `collectExprRefs`: appends every context reference in the expression to `out`. A reference is reported once as
/// its outermost chain, so `github.event.pull_request.number` is not also reported as `github.event`.
pub fn collect_expr_refs(n: &ExprNode, parent: Option<&ExprNode>, out: &mut Vec<ExprRef>) {
    match n {
        ExprNode::Variable { .. }
        | ExprNode::ObjectDeref { .. }
        | ExprNode::ArrayDeref { .. }
        | ExprNode::IndexAccess { .. } => {
            let (chain, dynamic, ok) = chain_of(n);
            if ok {
                out.push(ExprRef { chain, node: n.clone(), parent: parent_of(parent, n), negated: false });
            }
            for d in dynamic {
                collect_expr_refs(d, Some(n), out);
            }
            if !ok {
                // The receiver is not a context, e.g. fromJSON(needs.x.outputs.y).z
                match n {
                    ExprNode::ObjectDeref { receiver, .. } | ExprNode::ArrayDeref { receiver } => {
                        collect_expr_refs(receiver, Some(n), out)
                    }
                    ExprNode::IndexAccess { operand, .. } => collect_expr_refs(operand, Some(n), out),
                    _ => {}
                }
            }
        }
        ExprNode::NotOp { operand, .. } => {
            let start = out.len();
            collect_expr_refs(operand, Some(n), out);
            for r in &mut out[start..] {
                r.negated = true;
            }
        }
        ExprNode::CompareOp { left, right, .. } | ExprNode::LogicalOp { left, right, .. } => {
            collect_expr_refs(left, Some(n), out);
            collect_expr_refs(right, Some(n), out);
        }
        ExprNode::FuncCall { args, .. } => {
            for a in args {
                collect_expr_refs(a, Some(n), out);
            }
        }
        _ => {}
    }
}

/// `parseTemplateExprs`: parses every `${{ }}` expression of the string. The boolean is false when one of them
/// cannot be parsed. The expressions parsed before the failure are returned either way.
pub fn parse_template_exprs(value: &str) -> (Vec<ExprNode>, bool) {
    let mut nodes = Vec::new();
    let mut s = value;
    loop {
        let Some(i) = s.find("${{") else { return (nodes, true) };
        s = &s[i + 3..];
        let mut l = ExprLexer::new(s);
        match ExprParser::new().parse(&mut l) {
            Ok(e) if l.offset() != 0 => {
                nodes.push(e);
                s = &s[l.offset()..];
            }
            _ => return (nodes, false),
        }
    }
}

/// `conditionExprs`: the expressions of an `if:` condition, wrapped in `${{ }}` or not.
pub fn condition_exprs(s: Option<&Str>) -> (Vec<ExprNode>, bool) {
    let Some(s) = s else { return (Vec::new(), true) };
    if s.contains_expression() {
        return template_exprs(s);
    }
    match cond_expr(s) {
        Ok(e) => (vec![e], true),
        Err(_) => (Vec::new(), false),
    }
}

/// `String.exprRefs`: the references of the `${{ }}` expressions of the string. The boolean is false when an
/// expression cannot be parsed.
pub fn expr_refs(s: &Str) -> (Vec<ExprRef>, bool) {
    let (nodes, ok) = template_exprs(s);
    let mut refs = Vec::new();
    for n in &nodes {
        collect_expr_refs(n, None, &mut refs);
    }
    (refs, ok)
}

/// `stringExprRefs`: the references of the `${{ }}` expressions of a string. The boolean is false when an expression
/// cannot be parsed.
pub fn string_expr_refs(value: &str) -> (Vec<ExprRef>, bool) {
    let (nodes, ok) = parse_template_exprs(value);
    let mut refs = Vec::new();
    for n in &nodes {
        collect_expr_refs(n, None, &mut refs);
    }
    (refs, ok)
}

/// `refCovers`: the reference reads the target context path: the reference is a prefix of the target
/// (`toJSON(needs)` reads `needs.build.result`), the target is a prefix of the reference (`needs.build.result.x`), or
/// they only differ where one of them has a wildcard segment. The comparison ignores case.
pub fn ref_covers<S: AsRef<str>, T: AsRef<str>>(chain: &[S], target: &[T]) -> bool {
    chain.iter().zip(target).all(|(c, t)| {
        let (c, t) = (c.as_ref(), t.as_ref());
        c == "*" || t == "*" || go_equal_fold(c, t)
    })
}

/// The context references whose value is in the group: those written in it, in an operand of `||` or `&&` that can be
/// its value, or in an argument of format(), join() or toJSON(). A reference that is only compared or tested
/// (`${{ startsWith(github.ref, 'refs/tags/') }}`, `${{ github.ref && 'publish' }}`) gives a value that many refs
/// share, so it is not one. `concurrency-cancels-release`, `concurrency-cancels-prs` and `duplicate-triggers` ask
/// which values reach a concurrency group with it.
pub fn group_value_refs(g: &Str) -> Vec<Vec<String>> {
    fn collect(n: &ExprNode, out: &mut Vec<Vec<String>>) {
        match n {
            ExprNode::LogicalOp { kind, left, right } => match (kind, literal_truth(left)) {
                // `a && b` is b when a is truthy, and a only when a is falsy, which is an empty value that every ref
                // shares, so a is only a test. A falsy literal a is the value for every run.
                (LogicalOpKind::And, Some(false)) => {}
                (LogicalOpKind::And, _) => collect(right, out),
                // `a || b` is a when a is truthy and b when it is not. A truthy literal a is the value for every run.
                (LogicalOpKind::Or, Some(true)) => {}
                (LogicalOpKind::Or, _) => {
                    collect(left, out);
                    collect(right, out);
                }
            },
            // `case(c1, v1, c2, v2, default)` is the value of the first true condition, else the default. The
            // conditions are only tests. A falsy literal condition never selects its value, and a truthy literal one
            // selects it for every run, so that nothing after it is reachable.
            ExprNode::FuncCall { callee, args, .. } if go_equal_fold(callee, "case") => {
                let mut pairs = args.chunks_exact(2);
                let mut reachable = true;
                for pair in &mut pairs {
                    match literal_truth(&pair[0]) {
                        Some(false) => {}
                        Some(true) => {
                            collect(&pair[1], out);
                            reachable = false;
                            break;
                        }
                        None => collect(&pair[1], out),
                    }
                }
                if reachable && let Some(default) = pairs.remainder().first() {
                    collect(default, out);
                }
            }
            ExprNode::FuncCall { callee, args, .. }
                if ["format", "join", "tojson"].iter().any(|f| go_equal_fold(callee, f)) =>
            {
                args.iter().for_each(|a| collect(a, out));
            }
            _ => {
                let (chain, _, ok) = chain_of(n);
                if ok {
                    out.push(chain);
                }
            }
        }
    }
    let mut out = Vec::new();
    for n in &template_exprs(g).0 {
        collect(n, &mut out);
    }
    out
}

/// Whether a literal is truthy, or None for a node that is not a literal.
fn literal_truth(n: &ExprNode) -> Option<bool> {
    match n {
        ExprNode::Null { .. } => Some(false),
        ExprNode::Bool { value, .. } => Some(*value),
        ExprNode::Int { value, .. } => Some(*value != 0),
        ExprNode::Float { value, .. } => Some(*value != 0.0 && !value.is_nan()),
        ExprNode::String { value, .. } => Some(!value.is_empty()),
        _ => None,
    }
}

/// The set of context references found in the strings of a workflow (`refSet`).
#[derive(Debug, Clone, Default)]
pub struct RefSet {
    pub refs: Vec<ExprRef>,
    /// An expression could not be parsed. A reference may be hidden in it, so rules that report the absence of a
    /// reference must not report anything.
    pub unknown: bool,
}

impl RefSet {
    pub fn add_string(&mut self, s: &Str) {
        if !s.value.contains("${{") {
            return;
        }
        let (refs, ok) = expr_refs(s);
        self.refs.extend(refs);
        if !ok {
            self.unknown = true;
        }
    }

    /// `addCondition`: adds the references of an `if:` condition.
    pub fn add_condition(&mut self, s: Option<&Str>) {
        let Some(s) = s else { return };
        if s.contains_expression() {
            return; // already added with the other strings
        }
        match cond_expr(s) {
            Ok(e) => collect_expr_refs(&e, None, &mut self.refs),
            Err(_) => self.unknown = true,
        }
    }

    /// `reads`: some reference reads the context path.
    pub fn reads(&self, target: &[&str]) -> bool {
        self.refs.iter().any(|r| ref_covers(&r.chain, target))
    }
}

/// `workflowRefs`: the context references of every string of the workflow, including the `if:` conditions that are
/// not wrapped in `${{ }}`.
pub fn workflow_refs(w: &Workflow) -> RefSet {
    let mut rs = RefSet::default();
    walk_workflow_strings(w, &mut |s| rs.add_string(s));
    for j in w.jobs.iter().flat_map(|m| m.values()) {
        rs.add_condition(j.if_.as_ref());
        if let Some(s) = &j.snapshot {
            rs.add_condition(s.if_.as_ref());
        }
        for s in flatten_steps(j.steps.as_deref().unwrap_or_default()) {
            rs.add_condition(s.if_.as_ref());
        }
    }
    rs
}

/// `jobRefs`: [`workflow_refs`] for one job.
pub fn job_refs(j: &Job) -> RefSet {
    let mut rs = RefSet::default();
    walk_job_strings(j, &mut |s| rs.add_string(s));
    rs.add_condition(j.if_.as_ref());
    for s in flatten_steps(j.steps.as_deref().unwrap_or_default()) {
        rs.add_condition(s.if_.as_ref());
    }
    rs
}

/// `webhookEvents`: the webhook events of the workflow (`TriggerEvents`) with one of the names.
pub fn webhook_events<'w>(w: &'w Workflow, names: &[&str]) -> Vec<&'w WebhookEvent> {
    w.trigger_events()
        .into_iter()
        .filter_map(|e| match e {
            Event::Webhook(we) if names.iter().any(|n| go_equal_fold(&we.hook.value, n)) => Some(we.as_ref()),
            _ => None,
        })
        .collect()
}

/// `hasEvent`: the workflow is triggered by one of the events.
pub fn has_event(w: &Workflow, names: &[&str]) -> bool {
    w.trigger_events().iter().any(|e| names.contains(&e.event_name()))
}

/// A three-valued truth (`condTruth`): an expression may be known to be true, known to be false or depend on
/// something that the rule cannot know.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum CondTruth {
    #[default]
    Unknown,
    True,
    False,
}

impl CondTruth {
    /// `boolTri`.
    pub fn of(b: bool) -> CondTruth {
        if b { CondTruth::True } else { CondTruth::False }
    }
}

/// `triNot`.
pub fn tri_not(t: CondTruth) -> CondTruth {
    match t {
        CondTruth::True => CondTruth::False,
        CondTruth::False => CondTruth::True,
        CondTruth::Unknown => CondTruth::Unknown,
    }
}

/// What is known about a workflow run when a condition is evaluated (`scenario`): the event and, for events on a Git
/// ref, what the ref looks like.
#[derive(Debug, Clone, PartialEq, Eq, Default)]
pub struct Scenario {
    pub event: String,
    /// The full ref (`refs/heads/main`) when it is known exactly.
    pub ref_: String,
    /// What the ref is known to start with (`refs/tags/`) when it is not.
    pub ref_prefix: String,
}

/// A string that an expression evaluates to, as far as the scenario tells (`stringValue`).
#[derive(Debug, Clone, PartialEq, Eq, Default)]
pub struct StringValue {
    pub exact: String,
    /// `exact` is the value.
    pub known: bool,
    /// The value starts with the prefix (when `known` is false).
    pub prefix: String,
}

impl StringValue {
    fn known(s: &str) -> StringValue {
        StringValue { exact: s.to_string(), known: true, prefix: String::new() }
    }

    /// `equals`: compares the value with a literal like GitHub does, ignoring case.
    pub fn equals(&self, lit: &str) -> CondTruth {
        if self.known {
            return CondTruth::of(go_equal_fold(&self.exact, lit));
        }
        if !self.prefix.is_empty() && !go_to_lower(lit).starts_with(&go_to_lower(&self.prefix)) {
            return CondTruth::False;
        }
        CondTruth::Unknown
    }

    /// `startsWith`.
    pub fn starts_with(&self, lit: &str) -> CondTruth {
        let (l, p) = (go_to_lower(lit), go_to_lower(&self.prefix));
        if self.known {
            return CondTruth::of(go_to_lower(&self.exact).starts_with(&l));
        }
        if !p.is_empty() {
            if p.starts_with(&l) {
                return CondTruth::True;
            }
            if !l.starts_with(&p) {
                return CondTruth::False;
            }
        }
        CondTruth::Unknown
    }
}

/// `isPullRequestEvent`.
pub fn is_pull_request_event(e: &str) -> bool {
    matches!(e, "pull_request" | "pull_request_target" | "pull_request_review" | "pull_request_review_comment")
}

impl Scenario {
    fn ref_name(&self) -> StringValue {
        if !self.ref_.is_empty() {
            for p in ["refs/heads/", "refs/tags/"] {
                if let Some(r) = self.ref_.strip_prefix(p) {
                    return StringValue::known(r);
                }
            }
        }
        StringValue::default()
    }

    fn ref_type(&self) -> StringValue {
        let r = if self.ref_.is_empty() { &self.ref_prefix } else { &self.ref_ };
        if r.starts_with("refs/heads/") {
            StringValue::known("branch")
        } else if r.starts_with("refs/tags/") {
            StringValue::known("tag")
        } else {
            StringValue::default()
        }
    }

    /// `value`: the string that the node evaluates to in the scenario.
    pub fn value(&self, n: &ExprNode) -> StringValue {
        match n {
            ExprNode::String { value, .. } => return StringValue::known(value),
            ExprNode::Bool { value, .. } => return StringValue::known(if *value { "true" } else { "false" }),
            _ => {}
        }
        let (chain, _, ok) = chain_of(n);
        if !ok || chain.len() != 2 || chain[0] != "github" {
            return StringValue::default();
        }
        match chain[1].as_str() {
            "event_name" if !self.event.is_empty() => StringValue::known(&self.event),
            "ref" if !self.ref_.is_empty() => StringValue::known(&self.ref_),
            "ref" => StringValue { prefix: self.ref_prefix.clone(), ..Default::default() },
            "ref_name" => self.ref_name(),
            "ref_type" => self.ref_type(),
            // They are only set for pull requests and empty otherwise
            "head_ref" | "base_ref" if !self.event.is_empty() && !is_pull_request_event(&self.event) => {
                StringValue::known("")
            }
            _ => StringValue::default(),
        }
    }

    /// `eval`: evaluates a condition in the scenario. It knows the event name, the ref and string comparisons and
    /// gives up ([`CondTruth::Unknown`]) on everything else, so a result of true or false is certain.
    pub fn eval(&self, n: &ExprNode) -> CondTruth {
        match n {
            ExprNode::Bool { value, .. } => return CondTruth::of(*value),
            ExprNode::Null { .. } => return CondTruth::False,
            ExprNode::Int { value, .. } => return CondTruth::of(*value != 0),
            ExprNode::String { value, .. } => return CondTruth::of(!value.is_empty()),
            ExprNode::NotOp { operand, .. } => return tri_not(self.eval(operand)),
            ExprNode::LogicalOp { kind, left, right } => {
                let (l, r) = (self.eval(left), self.eval(right));
                return if *kind == LogicalOpKind::And {
                    if l == CondTruth::False || r == CondTruth::False {
                        CondTruth::False
                    } else if l == CondTruth::True && r == CondTruth::True {
                        CondTruth::True
                    } else {
                        CondTruth::Unknown
                    }
                } else if l == CondTruth::True || r == CondTruth::True {
                    CondTruth::True
                } else if l == CondTruth::False && r == CondTruth::False {
                    CondTruth::False
                } else {
                    CondTruth::Unknown
                };
            }
            ExprNode::CompareOp { kind, left, right } => {
                if !kind.is_equality_op() {
                    return CondTruth::Unknown;
                }
                let t = match (left.as_ref(), right.as_ref()) {
                    (_, ExprNode::String { value, .. }) => self.value(left).equals(value),
                    (ExprNode::String { value, .. }, _) => self.value(right).equals(value),
                    _ => return CondTruth::Unknown,
                };
                return if *kind == CompareOpKind::NotEq { tri_not(t) } else { t };
            }
            ExprNode::FuncCall { callee, args, .. } => {
                if go_equal_fold(callee, "startsWith")
                    && args.len() == 2
                    && let ExprNode::String { value, .. } = &args[1]
                {
                    return self.value(&args[0]).starts_with(value);
                }
                return CondTruth::Unknown;
            }
            _ => {}
        }
        let (chain, _, ok) = chain_of(n);
        if ok && chain.len() == 2 && chain[0] == "github" && (chain[1] == "head_ref" || chain[1] == "base_ref") {
            let v = self.value(n);
            if v.known {
                return CondTruth::of(!v.exact.is_empty());
            }
        }
        CondTruth::Unknown
    }

    /// `isTrue`: evaluates a boolean workflow field in the scenario and reports whether it is true. A literal is taken
    /// as it is. An expression is true only when the rule can tell from the event and the ref.
    pub fn is_true(&self, b: Option<&Bool>) -> bool {
        let Some(b) = b else { return false };
        let Some(e) = &b.expression else { return b.value };
        let (exprs, ok) = template_exprs(e);
        if !ok || exprs.len() != 1 || !e.is_expression_assigned() {
            return false;
        }
        self.eval(&exprs[0]) == CondTruth::True
    }
}

/// `statusFunctions`: the functions that stop GitHub from adding the implicit success() to the condition of a job or
/// a step.
pub const STATUS_FUNCTIONS: [&str; 4] = ["always", "cancelled", "failure", "success"];

/// `callsStatusFunction`: the condition calls one of the status check functions, possibly negated. success() counts
/// only when `count_success` is set because it is what the implicit check already is.
pub fn calls_status_function(exprs: &[ExprNode], count_success: bool) -> bool {
    let mut found = false;
    for e in exprs {
        visit_expr_node(e, |n, _, entering| {
            if let ExprNode::FuncCall { callee, .. } = n
                && entering
                && STATUS_FUNCTIONS.iter().any(|s| go_equal_fold(callee, s) && (count_success || *s != "success"))
            {
                found = true;
            }
        });
    }
    found
}

/// `jobIDsInOrder`: the keys of the jobs in the order the jobs are written.
pub fn job_ids_in_order(w: &Workflow) -> Vec<String> {
    let Some(jobs) = &w.jobs else { return Vec::new() };
    let mut ids: Vec<&String> = jobs.keys().collect();
    ids.sort_by(|a, b| {
        let (pa, pb) = (jobs[*a].pos, jobs[*b].pos);
        if pa != pb { (pa.line, pa.col).cmp(&(pb.line, pb.col)) } else { a.cmp(b) }
    });
    ids.into_iter().cloned().collect()
}

#[cfg(test)]
mod tests;
