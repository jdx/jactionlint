//! The semantic checker of expressions (expr_sema.go): the types of contexts, properties and function calls.

use std::borrow::Cow;
use std::collections::{BTreeMap, BTreeSet, HashMap};
use std::fmt;
use std::sync::OnceLock;

use super::ExprError;
use super::ast::{CompareOpKind, ExprNode, LogicalOpKind};
use super::json::{JsonResult, type_of_json};
use super::payload::EventPayload;
use super::types::{ArrayType, ExprType, ObjectType};
use super::untrusted::{UntrustedInputChecker, builtin_untrusted_inputs};
use jactionlint_core::gofmt::{go_equal_fold, go_quote, go_to_lower, quotes, sorted_quotes};

/// The ordinal of the number in English, such as `1st` or `12th`.
fn ordinal(i: usize) -> String {
    let suffix = match i % 10 {
        1 if i % 100 != 11 => "st",
        2 if i % 100 != 12 => "nd",
        3 if i % 100 != 13 => "rd",
        _ => "th",
    };
    format!("{i}{suffix}")
}

/// `strconv.Atoi` of a string of digits, which saturates at the maximum like Go.
fn atoi(s: &str) -> i64 {
    s.bytes().try_fold(0i64, |n, b| n.checked_mul(10)?.checked_add(i64::from(b - b'0'))).unwrap_or(i64::MAX)
}

/// The placeholders `{0}`, `{1}`, ... of the format string of `format()` (`parseFormatFuncSpecifiers`).
/// https://docs.github.com/en/actions/writing-workflows/choosing-what-your-workflow-does/evaluate-expressions-in-workflows-and-actions#format
pub(super) fn parse_format_func_specifiers(f: &str) -> BTreeSet<i64> {
    let mut ret = BTreeSet::new();
    let mut start: Option<usize> = None;
    let mut end: Option<usize> = None;

    for (i, r) in f.char_indices() {
        let Some(s) = start else {
            // Before a specifier
            if r == '{' {
                start = Some(i + 1); // an opening brace
            }
            continue;
        };

        let Some(e) = end else {
            // Inside a specifier
            if r == '{' && i == s {
                start = None; // an escaped '{'
            } else if r == '}' {
                if i == s {
                    start = None; // an empty specifier '{}'
                } else {
                    end = Some(i); // the closing brace
                }
            } else if !r.is_ascii_digit() {
                start = if r == '{' { Some(i + 1) } else { None };
            }
            continue;
        };

        // After a specifier
        if r == '}' {
            continue; // the specifier is known when the '}' end
        }
        if (i - e) % 2 == 1 {
            // An odd number of closing braces closes the specifier: '{0}}}' has a specifier but '{0}}}}' does not
            ret.insert(atoi(&f[s..e]));
        }
        start = if r == '{' { Some(i + 1) } else { None };
        end = None;
    }

    // The input ends with the '}' of a specifier
    if let (Some(s), Some(e)) = (start, end)
        && (f.len() - e) % 2 == 1
    {
        ret.insert(atoi(&f[s..e]));
    }

    ret
}

/// The signature of a function (`FuncSignature`).
#[derive(Debug, Clone, PartialEq)]
pub struct FuncSignature {
    pub name: String,
    pub ret: ExprType,
    /// The types of the parameters. With `variable_length_params`, the last one may be repeated.
    pub params: Vec<ExprType>,
    /// The last parameter may be given any number of times, including zero. `params` is then not empty.
    pub variable_length_params: bool,
    /// The function returns a constant when all its arguments are constants.
    pub is_const_func: bool,
}

impl fmt::Display for FuncSignature {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        let ts: Vec<String> = self.params.iter().map(ToString::to_string).collect();
        let elip = if self.variable_length_params { "..." } else { "" };
        write!(f, "{}({}{elip}) -> {}", self.name, ts.join(", "), self.ret)
    }
}

/// The signatures of functions by name in lower case. A function may have several signatures (overloads).
pub type FuncTable = HashMap<String, Vec<FuncSignature>>;

fn sig(name: &str, ret: ExprType, params: Vec<ExprType>, variable: bool, is_const: bool) -> FuncSignature {
    FuncSignature { name: name.to_string(), ret, params, variable_length_params: variable, is_const_func: is_const }
}

/// The built-in functions (`BuiltinFuncSignatures`). The names are in lower case because function names are
/// case-insensitive. https://docs.github.com/en/actions/learn-github-actions/expressions#functions
pub fn builtin_func_signatures() -> &'static FuncTable {
    static FUNCS: OnceLock<FuncTable> = OnceLock::new();
    FUNCS.get_or_init(|| {
        use ExprType::{Any, Bool, String as Str};
        let arr = ExprType::array;
        let table = [
            (
                "contains",
                vec![
                    sig("contains", Bool, vec![Str, Str], false, true),
                    sig("contains", Bool, vec![arr(Any), Any], false, true),
                ],
            ),
            ("startswith", vec![sig("startsWith", Bool, vec![Str, Str], false, true)]),
            ("endswith", vec![sig("endsWith", Bool, vec![Str, Str], false, true)]),
            ("format", vec![sig("format", Str, vec![Str, Any], true, true)]),
            (
                "join",
                vec![
                    sig("join", Str, vec![arr(Str), Str], false, true),
                    // Without the second parameter, the values are joined with ','
                    sig("join", Str, vec![arr(Str)], false, true),
                ],
            ),
            ("tojson", vec![sig("toJSON", Str, vec![Any], false, true)]),
            ("fromjson", vec![sig("fromJSON", Any, vec![Str], false, false)]),
            ("hashfiles", vec![sig("hashFiles", Str, vec![Str], true, false)]),
            ("success", vec![sig("success", Bool, vec![], false, false)]),
            ("always", vec![sig("always", Bool, vec![], false, false)]),
            ("cancelled", vec![sig("cancelled", Bool, vec![], false, false)]),
            ("failure", vec![sig("failure", Bool, vec![], false, false)]),
            ("case", vec![sig("case", Any, vec![Bool, Any, Any], true, true)]),
        ];
        table.into_iter().map(|(n, s)| (n.to_string(), s)).collect()
    })
}

fn props(pairs: &[(&str, ExprType)]) -> BTreeMap<String, ExprType> {
    pairs.iter().map(|(k, v)| (k.to_string(), v.clone())).collect()
}

/// The types of the contexts (`BuiltinGlobalVariableTypes`).
/// https://docs.github.com/en/actions/learn-github-actions/contexts
pub fn builtin_global_variable_types() -> &'static HashMap<&'static str, ExprType> {
    static VARS: OnceLock<HashMap<&'static str, ExprType>> = OnceLock::new();
    VARS.get_or_init(|| {
        use ExprType::{Bool, Number, String as Str};
        let strict = |p: &[(&str, ExprType)]| ExprType::Object(ObjectType::new_strict(props(p)));
        let map = |t: ExprType| ExprType::Object(ObjectType::new_map(t));
        HashMap::from([
            // https://docs.github.com/en/actions/writing-workflows/choosing-what-your-workflow-does/accessing-contextual-information-about-workflow-runs#github-context
            (
                "github",
                strict(&[
                    ("action", Str),
                    ("action_path", Str), // composite actions only
                    ("action_ref", Str),
                    ("action_repository", Str),
                    ("action_status", Str), // composite actions only
                    ("actor", Str),
                    ("actor_id", Str),
                    ("api_url", Str),
                    ("artifact_cache_size_limit", Number), // undocumented
                    ("artifacts", Str), // the file of workflow artifact declarations, documented behind a feature flag
                    ("artifacts_list", Str), // the file of aggregated workflow artifacts, behind a feature flag
                    ("base_ref", Str),
                    ("env", Str),
                    ("event", ExprType::Object(ObjectType::new_empty())), // a stricter type of the payload is possible
                    ("event_name", Str),
                    ("event_path", Str),
                    ("graphql_url", Str),
                    ("head_ref", Str),
                    ("job", Str),
                    ("job_workflow_sha", Str), // undocumented in the github context; an OIDC token claim
                    ("output", Str),           // undocumented
                    ("path", Str),
                    ("ref", Str),
                    ("ref_name", Str),
                    ("ref_protected", Bool),
                    ("ref_type", Str),
                    ("repository", Str),
                    ("repository_id", Str),
                    ("repository_owner", Str),
                    ("repository_owner_id", Str),
                    ("repository_visibility", Str), // undocumented
                    ("repositoryurl", Str),         // repositoryUrl
                    ("retention_days", Number),
                    ("run_attempt", Str),
                    ("run_id", Str),
                    ("run_number", Str),
                    ("secret_source", Str),
                    ("server_url", Str),
                    ("sha", Str),
                    ("state", Str),        // undocumented
                    ("step_summary", Str), // undocumented
                    ("token", Str),
                    ("triggering_actor", Str),
                    ("workflow", Str),
                    ("workflow_ref", Str),
                    ("workflow_sha", Str),
                    ("workspace", Str),
                ]),
            ),
            // https://docs.github.com/en/actions/learn-github-actions/contexts#env-context
            ("env", map(Str)),
            // https://docs.github.com/en/actions/learn-github-actions/contexts#job-context
            (
                "job",
                strict(&[
                    ("check_run_id", Number),
                    ("container", strict(&[("id", Str), ("network", Str)])),
                    ("services", map(strict(&[("id", Str), ("network", Str), ("ports", map(Str))]))),
                    ("status", Str),
                    ("workflow_file_path", Str),
                    ("workflow_ref", Str),
                    ("workflow_repository", Str),
                    ("workflow_sha", Str),
                ]),
            ),
            // https://docs.github.com/en/actions/learn-github-actions/contexts#steps-context
            ("steps", ExprType::Object(ObjectType::new_empty_strict())), // updated for each job
            // https://docs.github.com/en/actions/learn-github-actions/contexts#runner-context
            (
                "runner",
                strict(&[
                    ("name", Str),
                    ("os", Str),
                    ("arch", Str),
                    ("temp", Str),
                    ("tool_cache", Str),
                    ("debug", Str),
                    ("environment", Str), // https://github.com/github/docs/issues/32443
                ]),
            ),
            // https://docs.github.com/en/actions/learn-github-actions/contexts#secrets-context
            ("secrets", map(Str)),
            // https://docs.github.com/en/actions/learn-github-actions/contexts#strategy-context
            (
                "strategy",
                ExprType::Object(ObjectType::new(props(&[
                    ("fail-fast", Bool),
                    ("job-index", Number),
                    ("job-total", Number),
                    ("max-parallel", Number),
                ]))),
            ),
            // https://docs.github.com/en/actions/learn-github-actions/contexts#matrix-context
            ("matrix", ExprType::Object(ObjectType::new_empty_strict())), // updated for each job
            // https://docs.github.com/en/actions/learn-github-actions/contexts#needs-context
            ("needs", ExprType::Object(ObjectType::new_empty_strict())), // updated for each job
            // https://docs.github.com/en/actions/learn-github-actions/contexts#inputs-context
            ("inputs", ExprType::Object(ObjectType::new_empty_strict())),
            // https://docs.github.com/en/actions/learn-github-actions/contexts#vars-context
            ("vars", map(Str)),
        ])
    })
}

/// The special functions, which are available only at some workflow keys, and the keys (`SpecialFunctionNames` in
/// availability.go, which is generated from
/// https://docs.github.com/en/actions/learn-github-actions/contexts#context-availability).
///
/// It is a copy of `jactionlint_data::availability::special_function_names`, which a test compares it with: the
/// rest of availability.go (`WorkflowKeyAvailability`, `AllContexts`), which the expression rule needs to call
/// `set_context_availability` and `set_special_function_availability`, is in jactionlint-data.
pub fn special_function_names() -> &'static [(&'static str, &'static [&'static str])] {
    const IFS: &[&str] = &["jobs.<job_id>.if", "jobs.<job_id>.steps.if", "jobs.<job_id>.snapshot.if"];
    &[
        ("always", IFS),
        ("cancelled", IFS),
        ("failure", IFS),
        (
            "hashfiles",
            &[
                "jobs.<job_id>.steps.continue-on-error",
                "jobs.<job_id>.steps.env",
                "jobs.<job_id>.steps.if",
                "jobs.<job_id>.steps.name",
                "jobs.<job_id>.steps.run",
                "jobs.<job_id>.steps.timeout-minutes",
                "jobs.<job_id>.steps.with",
                "jobs.<job_id>.steps.working-directory",
                "jobs.<job_id>.snapshot.if",
            ],
        ),
        ("success", IFS),
    ]
}

type VarTable = HashMap<&'static str, Cow<'static, ExprType>>;

/// What the checker knows of the place of the expression.
#[derive(Debug, Clone)]
struct Env {
    funcs: Cow<'static, FuncTable>,
    /// The contexts when one was updated. `None` is the built-in table.
    vars: Option<VarTable>,
    available_contexts: Vec<String>,
    available_special_funcs: Vec<String>,
    config_vars: Option<Vec<String>>,
    config_secrets: Option<Vec<String>>,
    payload: Option<EventPayload>,
}

impl Env {
    fn var(&self, name: &str) -> Option<&ExprType> {
        match &self.vars {
            None => builtin_global_variable_types().get(name),
            Some(vars) => vars.get(name).map(AsRef::as_ref),
        }
    }

    fn var_names(&self) -> Vec<&'static str> {
        match &self.vars {
            None => builtin_global_variable_types().keys().copied().collect(),
            Some(vars) => vars.keys().copied().collect(),
        }
    }

    fn vars_mut(&mut self) -> &mut VarTable {
        self.vars.get_or_insert_with(|| {
            builtin_global_variable_types().iter().map(|(k, v)| (*k, Cow::Borrowed(v))).collect()
        })
    }
}

/// The semantic checker of expressions (`ExprSemanticsChecker`). It checks the types of the values of an expression
/// and other semantics such as the arguments of `format()`.
/// - https://docs.github.com/en/actions/learn-github-actions/contexts
/// - https://docs.github.com/en/actions/learn-github-actions/expressions
#[derive(Debug, Clone)]
pub struct ExprSemanticsChecker {
    env: Env,
    untrusted: Option<UntrustedInputChecker>,
}

impl ExprSemanticsChecker {
    /// A checker (`NewExprSemanticsChecker`). With `check_untrusted_input`, it reports untrusted inputs such as
    /// `github.event.issue.title`. `config_vars` and `config_secrets` are the configuration variables and secrets
    /// of jactionlint.yaml: `None` does not check them, and an empty list allows none.
    pub fn new(
        check_untrusted_input: bool,
        config_vars: Option<Vec<String>>,
        config_secrets: Option<Vec<String>>,
    ) -> ExprSemanticsChecker {
        ExprSemanticsChecker {
            env: Env {
                funcs: Cow::Borrowed(builtin_func_signatures()),
                vars: None,
                available_contexts: Vec::new(),
                available_special_funcs: Vec::new(),
                config_vars,
                config_secrets,
                payload: None,
            },
            untrusted: check_untrusted_input.then(|| UntrustedInputChecker::new(builtin_untrusted_inputs().clone())),
        }
    }

    /// Replaces the functions which can be called, for tests.
    pub fn set_functions(&mut self, funcs: FuncTable) {
        self.env.funcs = Cow::Owned(funcs);
    }

    fn set_var(&mut self, name: &'static str, ty: ExprType) {
        self.env.vars_mut().insert(name, Cow::Owned(ty));
    }

    /// Sets the type of the `matrix` context, which the `matrix` of the job decides.
    pub fn update_matrix(&mut self, ty: ObjectType) {
        self.set_var("matrix", ExprType::Object(ty));
    }

    /// Sets the type of the `steps` context.
    pub fn update_steps(&mut self, ty: ObjectType) {
        self.set_var("steps", ExprType::Object(ty));
    }

    /// Sets the type of the `needs` context.
    pub fn update_needs(&mut self, ty: ObjectType) {
        self.set_var("needs", ExprType::Object(ty));
    }

    /// Sets the type of the `secrets` context. The secrets which GitHub supplies are added.
    pub fn update_secrets(&mut self, ty: ObjectType) {
        // ACTIONS_STEP_DEBUG and ACTIONS_RUNNER_DEBUG seem to be supplied by the caller of the workflow (#130)
        let mut copied = ObjectType::new_strict(props(&[
            ("github_token", ExprType::String),
            ("actions_step_debug", ExprType::String),
            ("actions_runner_debug", ExprType::String),
        ]));
        copied.props.extend(ty.props);
        self.set_var("secrets", ExprType::Object(copied));
    }

    /// Sets the type of the `inputs` context. When it was set already (a workflow with both `workflow_call` and
    /// `workflow_dispatch`), the types are merged (#263).
    pub fn update_inputs(&mut self, ty: ObjectType) {
        let merged = match self.env.var("inputs") {
            Some(ExprType::Object(o)) if !(o.props.is_empty() && o.is_strict()) => {
                ExprType::Object(o.clone().merge(ty))
            }
            _ => ExprType::Object(ty),
        };
        self.set_var("inputs", merged);
    }

    /// Sets the types of `inputs` and `github.event.inputs` from the inputs of `workflow_dispatch`. The properties
    /// of `github.event.inputs` are always strings.
    pub fn update_dispatch_inputs(&mut self, ty: ObjectType) {
        let names: BTreeMap<String, ExprType> = ty.props.keys().map(|n| (n.clone(), ExprType::String)).collect();
        self.update_inputs(ty);
        let github = self.env.vars_mut().get_mut("github").map(Cow::to_mut);
        if let Some(ExprType::Object(github)) = github
            && let Some(ExprType::Object(event)) = github.props.get_mut("event")
        {
            event.props.insert("inputs".to_string(), ExprType::Object(ObjectType::new_strict(names)));
        }
    }

    /// Sets what is known of the payload of the events of the workflow. With it, the checker reports a property of
    /// `github.event` which no event of the workflow has; the type of `github.event` stays an untyped object.
    pub fn set_event_payload(&mut self, payload: Option<EventPayload>) {
        self.env.payload = payload;
    }

    /// Sets the type of the `jobs` context.
    pub fn update_jobs(&mut self, ty: ObjectType) {
        self.set_var("jobs", ExprType::Object(ty));
    }

    /// Sets the contexts which are available, in lower case. Without it, no context is available.
    /// https://docs.github.com/en/actions/learn-github-actions/contexts#context-availability
    pub fn set_context_availability<S: AsRef<str>>(&mut self, avail: &[S]) {
        self.env.available_contexts = avail.iter().map(|s| s.as_ref().to_string()).collect();
    }

    /// Sets the special functions which are available, in lower case. Without it, no special function is.
    pub fn set_special_function_availability<S: AsRef<str>>(&mut self, avail: &[S]) {
        self.env.available_special_funcs = avail.iter().map(|s| s.as_ref().to_string()).collect();
    }

    /// Checks the expression (`Check`). It returns the type of the expression and the errors.
    pub fn check(&mut self, expr: &ExprNode) -> (ExprType, Vec<ExprError>) {
        if let Some(u) = &mut self.untrusted {
            u.init();
        }
        let mut w = Walker { env: &self.env, errs: Vec::new(), untrusted: self.untrusted.as_mut() };
        let ty = w.check(expr).into_owned();
        let mut errs = w.errs;
        if let Some(p) = &self.env.payload {
            p.check(expr, &mut errs);
        }
        if let Some(u) = &mut self.untrusted {
            u.on_visit_end();
            errs.extend_from_slice(u.errs());
        }
        (ty, errs)
    }

    /// Reports whether the expression is a constant (`IsConstant`), such as `1 == 2`, `(!true && 'foo') || 'bar'`,
    /// `startsWith('foobar', 'foo')` or `format('{0}', 1)`.
    pub fn is_constant(&self, expr: &ExprNode) -> bool {
        match expr {
            ExprNode::Null { .. }
            | ExprNode::Bool { .. }
            | ExprNode::Int { .. }
            | ExprNode::Float { .. }
            | ExprNode::String { .. } => true,
            ExprNode::Variable { .. }
            | ExprNode::ObjectDeref { .. }
            | ExprNode::ArrayDeref { .. }
            | ExprNode::IndexAccess { .. } => false,
            ExprNode::NotOp { operand, .. } => self.is_constant(operand),
            ExprNode::CompareOp { left, right, .. } | ExprNode::LogicalOp { left, right, .. } => {
                self.is_constant(left) && self.is_constant(right)
            }
            ExprNode::FuncCall { callee, args, .. } => {
                if !args.iter().all(|a| self.is_constant(a)) {
                    return false;
                }
                match self.env.funcs.get(&go_to_lower(callee)) {
                    Some(sigs) => sigs.iter().all(|s| s.is_const_func),
                    None => false,
                }
            }
        }
    }
}

/// The type of a child of the type: borrowed when the type is.
fn project<'v>(ty: Cow<'v, ExprType>, f: impl for<'a> Fn(&'a ExprType) -> Option<&'a ExprType>) -> Cow<'v, ExprType> {
    match ty {
        Cow::Borrowed(t) => f(t).map_or(Cow::Owned(ExprType::Any), Cow::Borrowed),
        Cow::Owned(t) => Cow::Owned(f(&t).cloned().unwrap_or(ExprType::Any)),
    }
}

fn prop_of<'a>(t: &'a ExprType, name: &str) -> Option<&'a ExprType> {
    t.as_object()?.props.get(name)
}

fn mapped_of(t: &ExprType) -> Option<&ExprType> {
    t.as_object()?.mapped.as_deref()
}

const ANY: Cow<'static, ExprType> = Cow::Owned(ExprType::Any);

fn validate_compare_op_operands(op: CompareOpKind, l: &ExprType, r: &ExprType) -> bool {
    use ExprType::*;
    // https://docs.github.com/en/actions/learn-github-actions/expressions#operators
    if op.is_equality_op() {
        match l {
            Any | Null => true,
            // Objects and arrays are coerced to NaN, so the comparison is always false
            Number | Bool | String => !matches!(r, Object(_) | Array(_)),
            Object(_) => matches!(r, Object(_) | Null | Any),
            Array(la) => match r {
                Array(ra) => validate_compare_op_operands(op, &la.elem, &ra.elem),
                Null | Any => true,
                _ => false,
            },
        }
    } else {
        // null, bool, arrays and objects cannot be compared with these operators
        match l {
            Any | Number | String => !matches!(r, Null | Bool | Object(_) | Array(_)),
            Null | Bool | Object(_) | Array(_) => false,
        }
    }
}

/// The ranking of the error of a signature which did not fit a call: the later the argument at fault, the better
/// the signature fits (`overloadProgress`).
fn overload_progress(e: &ExprError) -> i64 {
    if e.message.starts_with("number of arguments is wrong") {
        return -1;
    }
    e.offset as i64
}

fn check_func_signature(
    n: &ExprNode,
    args: &[ExprNode],
    sig: &FuncSignature,
    tys: &[Cow<ExprType>],
) -> Option<ExprError> {
    let (lp, la) = (sig.params.len(), tys.len());
    if sig.variable_length_params && lp > la || !sig.variable_length_params && lp != la {
        let at_least = if sig.variable_length_params { "at least " } else { "" };
        return Some(ExprError::at_token(
            "invalid-function-call",
            n.token(),
            format!(
                "number of arguments is wrong. function {} takes {at_least}{lp} parameters but {la} arguments are given",
                go_quote(&sig.to_string())
            ),
        ));
    }

    let not_assignable = |i: usize, p: &ExprType, a: &ExprType| {
        ExprError::at_token(
            "invalid-function-call",
            args[i].token(),
            format!(
                "{} argument of function call is not assignable. {} cannot be assigned to {}. called function type is {}",
                ordinal(i + 1),
                go_quote(&a.to_string()),
                go_quote(&p.to_string()),
                go_quote(&sig.to_string())
            ),
        )
    };

    for (i, p) in sig.params.iter().enumerate() {
        if !p.assignable(&tys[i]) {
            return Some(not_assignable(i, p, &tys[i]));
        }
    }

    // Unlike in many languages, the variable length parameter must be given at least once, which is useful to
    // check hashFiles() and format()
    if sig.variable_length_params {
        let p = &sig.params[lp - 1];
        for (i, a) in tys.iter().enumerate().skip(lp) {
            if !p.assignable(a) {
                return Some(not_assignable(i, p, a));
            }
        }
    }

    None
}

/// The walk of a syntax tree by the checker. The types are borrowed from the tables of the checker when they can.
struct Walker<'v, 'u> {
    env: &'v Env,
    errs: Vec<ExprError>,
    untrusted: Option<&'u mut UntrustedInputChecker>,
}

impl<'v> Walker<'v, '_> {
    /// Reports a type error.
    fn errorf(&mut self, n: &ExprNode, msg: String) {
        self.error_id("expression-type", n, msg);
    }

    fn error_id(&mut self, id: &'static str, n: &ExprNode, msg: String) {
        self.errs.push(ExprError::at_token(id, n.token(), msg));
    }

    fn check_available_context(&mut self, n: &ExprNode, name: &str) -> bool {
        let ctx = go_to_lower(name);
        let env = self.env;
        let avail = &env.available_contexts;
        if avail.contains(&ctx) {
            return true;
        }
        let notes = match avail.len() {
            0 => "no context is available here".to_string(),
            1 => format!("available context is {}", quotes(avail)),
            _ => format!("available contexts are {}", quotes(avail)),
        };
        self.error_id(
            "context-availability",
            n,
            format!(
                "context {} is not allowed here. {notes}. see https://docs.github.com/en/actions/learn-github-actions/contexts#context-availability for more details",
                go_quote(name)
            ),
        );
        false
    }

    fn check_special_function_availability(&mut self, n: &ExprNode, callee: &str) {
        let f = go_to_lower(callee);
        let Some((_, allowed)) = special_function_names().iter().find(|(name, _)| *name == f) else {
            return; // not a special function
        };
        let env = self.env;
        if env.available_special_funcs.contains(&f) {
            return;
        }
        let q = go_quote(callee);
        self.error_id(
            "context-availability",
            n,
            format!(
                "calling function {q} is not allowed here. {q} is only available in {}. see https://docs.github.com/en/actions/learn-github-actions/contexts#context-availability for more details",
                quotes(allowed)
            ),
        );
    }

    fn check_variable(&mut self, n: &ExprNode, name: &str) -> Cow<'v, ExprType> {
        let env = self.env;
        let Some(v) = env.var(name) else {
            let names = env.var_names();
            self.error_id(
                "undefined-property",
                n,
                format!(
                    "undefined variable {}. available variables are {}",
                    go_quote(&n.token().value),
                    sorted_quotes(&names)
                ),
            );
            return ANY;
        };
        if !self.check_available_context(n, name) {
            // The context cannot be used here at all, which is the one finding. What is read from it is not looked at
            return ANY;
        }
        Cow::Borrowed(v)
    }

    fn check_object_deref(&mut self, n: &ExprNode, receiver: &ExprNode, property: &str) -> Cow<'v, ExprType> {
        let ty = self.check(receiver);
        match &*ty {
            ExprType::Any => ANY,
            ExprType::Object(o) => {
                if o.props.contains_key(property) {
                    return project(ty, |t| prop_of(t, property));
                }
                if o.mapped.is_some() {
                    if let ExprNode::Variable { name, .. } = receiver {
                        if name == "vars" {
                            self.check_config_variables(n, property);
                        }
                        if name == "secrets" {
                            self.check_config_secrets(n, property);
                        }
                    }
                    return project(ty, mapped_of);
                }
                self.error_id(
                    "undefined-property",
                    n,
                    format!("property {} is not defined in object type {ty}", go_quote(property)),
                );
                ANY
            }
            ExprType::Array(a) => {
                if !a.deref {
                    let msg = format!(
                        "receiver of object dereference {} must be type of object but got {}",
                        go_quote(property),
                        go_quote(&ty.to_string())
                    );
                    self.errorf(n, msg);
                    return ANY;
                }
                match &*a.elem {
                    ExprType::Any => ty, // the elements of any type map to any type
                    ExprType::Object(et) => {
                        // The property of the elements of the filtered array
                        let elem = if let Some(t) = et.props.get(property) {
                            t.clone()
                        } else if let Some(m) = &et.mapped {
                            (**m).clone()
                        } else {
                            let msg = format!(
                                "property {} is not defined in object type {et} as element of filtered array",
                                go_quote(property)
                            );
                            self.error_id("undefined-property", n, msg);
                            ExprType::Any
                        };
                        Cow::Owned(ExprType::Array(ArrayType { elem: Box::new(elem), deref: true }))
                    }
                    elem => {
                        let msg = format!(
                            "property filtered by {} at object filtering must be type of object but got {}",
                            go_quote(property),
                            go_quote(&elem.to_string())
                        );
                        self.errorf(n, msg);
                        ANY
                    }
                }
            }
            _ => {
                let msg = format!(
                    "receiver of object dereference {} must be type of object but got {}",
                    go_quote(property),
                    go_quote(&ty.to_string())
                );
                self.errorf(n, msg);
                ANY
            }
        }
    }

    fn check_config_variables(&mut self, n: &ExprNode, property: &str) {
        // https://docs.github.com/en/actions/learn-github-actions/variables#naming-conventions-for-configuration-variables
        let q = go_quote(property);
        if property.starts_with("github_") {
            self.error_id(
                "undefined-property",
                n,
                format!("configuration variable name {q} must not start with the GITHUB_ prefix (case insensitive). note: see the convention at https://docs.github.com/en/actions/learn-github-actions/variables#naming-conventions-for-configuration-variables"),
            );
            return;
        }
        // The parser made the property lower case, and checked that it does not start with a number
        if !property.chars().all(|r| r.is_ascii_digit() || r.is_ascii_lowercase() || r == '_') {
            self.error_id(
                "undefined-property",
                n,
                format!("configuration variable name {q} can only contain alphabets, decimal numbers, and '_'. note: see the convention at https://docs.github.com/en/actions/learn-github-actions/variables#naming-conventions-for-configuration-variables"),
            );
            return;
        }

        let env = self.env;
        let Some(vars) = &env.config_vars else {
            return;
        };
        if vars.is_empty() {
            self.error_id(
                "undefined-property",
                n,
                format!("no configuration variable is allowed since the variables list is empty in jactionlint.yaml. you may forget adding the variable {q} to the list"),
            );
            return;
        }
        if vars.iter().any(|v| go_equal_fold(v, property)) {
            return;
        }
        let msg = format!(
            "undefined configuration variable {q}. defined configuration variables in jactionlint.yaml are {}",
            sorted_quotes(vars)
        );
        self.error_id("undefined-property", n, msg);
    }

    fn check_config_secrets(&mut self, n: &ExprNode, property: &str) {
        let env = self.env;
        let Some(secrets) = &env.config_secrets else {
            return;
        };
        // GITHUB_TOKEN is always provided by GitHub Actions, without listing it in the configuration
        if go_equal_fold(property, "GITHUB_TOKEN") {
            return;
        }
        let q = go_quote(property);
        if secrets.is_empty() {
            self.error_id(
                "undefined-property",
                n,
                format!("no secret is allowed since the secrets list is empty in jactionlint.yaml. you may forget adding the secret {q} to the list"),
            );
            return;
        }
        if secrets.iter().any(|s| go_equal_fold(s, property)) {
            return;
        }
        let msg = format!("undefined secret {q}. defined secrets in jactionlint.yaml are {}", sorted_quotes(secrets));
        self.error_id("undefined-property", n, msg);
    }

    fn check_array_deref(&mut self, n: &ExprNode, receiver: &ExprNode) -> Cow<'v, ExprType> {
        let filtered_any = || Cow::Owned(ExprType::Array(ArrayType { elem: Box::new(ExprType::Any), deref: true }));
        let ty = self.check(receiver);
        match &*ty {
            ExprType::Any => filtered_any(),
            ExprType::Array(_) => {
                // TODO: the Go checker sets Deref on the array type in place, which also changes the type of the
                // context it came from (such as an array in the matrix), so that a later `.prop` of the array is
                // accepted. Here the change is made on a copy.
                let mut t = ty.into_owned();
                if let ExprType::Array(a) = &mut t {
                    a.deref = true;
                }
                Cow::Owned(t)
            }
            ExprType::Object(o) => {
                // Object filtering is available for objects, not only arrays (#66)
                if let Some(mapped) = &o.mapped {
                    // A map object or a loose object
                    return match &**mapped {
                        ExprType::Any => filtered_any(),
                        ExprType::Object(m) => Cow::Owned(ExprType::Array(ArrayType {
                            elem: Box::new(ExprType::Object(m.clone())),
                            deref: true,
                        })),
                        m => {
                            let msg = format!(
                                "elements of object at receiver of object filtering `.*` must be type of object but got {}. the type of receiver was {}",
                                go_quote(&m.to_string()),
                                go_quote(&ty.to_string())
                            );
                            self.errorf(n, msg);
                            ANY
                        }
                    };
                }
                // A strict object
                if !o.props.values().any(|t| matches!(t, ExprType::Object(_))) {
                    let msg = format!(
                        "object type {} cannot be filtered by object filtering `.*` since it has no object element",
                        go_quote(&ty.to_string())
                    );
                    self.errorf(n, msg);
                    return ANY;
                }
                filtered_any()
            }
            _ => {
                let msg = format!(
                    "receiver of object filtering `.*` must be type of array or object but got {}",
                    go_quote(&ty.to_string())
                );
                self.errorf(n, msg);
                ANY
            }
        }
    }

    fn check_index_access(&mut self, n: &ExprNode, operand: &ExprNode, index: &ExprNode) -> Cow<'v, ExprType> {
        // The index is checked before the operand so that the untrusted input checker works with nested accesses
        // like foo[aaa.bbb].bar: nesting is top-down and the checks of accesses are bottom-up.
        let idx = self.check(index);
        let ty = self.check(operand);
        match &*ty {
            ExprType::Any => ANY,
            ExprType::Array(_) => match &*idx {
                ExprType::Any | ExprType::Number => project(ty, |t| match t {
                    ExprType::Array(a) => Some(&*a.elem),
                    _ => None,
                }),
                _ => {
                    let msg =
                        format!("index access of array must be type of number but got {}", go_quote(&idx.to_string()));
                    self.errorf(index, msg);
                    ANY
                }
            },
            ExprType::Object(o) => match &*idx {
                ExprType::Any => ANY,
                ExprType::String => {
                    // An index access with a string literal like foo['bar']
                    if let ExprNode::String { value, .. } = index {
                        if o.props.contains_key(value) {
                            return project(ty, |t| prop_of(t, value));
                        }
                        if o.mapped.is_none() {
                            let msg = format!("property {} is not defined in object type {ty}", go_quote(value));
                            self.error_id("undefined-property", n, msg);
                        }
                    }
                    if o.mapped.is_some() {
                        return project(ty, mapped_of);
                    }
                    ANY
                }
                _ => {
                    let msg = format!(
                        "property access of object must be type of string but got {}",
                        go_quote(&idx.to_string())
                    );
                    self.errorf(index, msg);
                    ANY
                }
            },
            _ => {
                let msg = format!(
                    "index access operand must be type of object or array but got {}",
                    go_quote(&ty.to_string())
                );
                self.errorf(n, msg);
                ANY
            }
        }
    }

    fn check_builtin_func_call(
        &mut self,
        n: &ExprNode,
        callee: &str,
        args: &[ExprNode],
        sig: &'v FuncSignature,
    ) -> Cow<'v, ExprType> {
        self.check_special_function_availability(n, callee);

        // Special checks of some built-in functions
        match go_to_lower(callee).as_str() {
            "format" => {
                let Some(ExprNode::String { value, .. }) = args.first() else {
                    return Cow::Borrowed(&sig.ret);
                };
                let l = args.len() - 1; // without the format string
                let mut holders = parse_format_func_specifiers(value);
                let q = go_quote(value);
                for i in 0..l {
                    if !holders.remove(&(i as i64)) {
                        self.error_id(
                            "invalid-function-call",
                            n,
                            format!("format string {q} does not contain placeholder {{{i}}}. remove argument which is unused in the format string"),
                        );
                    }
                }
                for i in holders {
                    self.error_id(
                        "invalid-function-call",
                        n,
                        format!(
                            "format string {q} contains placeholder {{{i}}} but only {l} arguments are given to format"
                        ),
                    );
                }
            }
            "fromjson" => {
                let Some(lit @ ExprNode::String { value, .. }) = args.first() else {
                    return Cow::Borrowed(&sig.ret);
                };
                match type_of_json(value) {
                    JsonResult::Type(t) => return Cow::Owned(t),
                    JsonResult::SyntaxError { offset, message } => {
                        self.error_id(
                            "invalid-function-call",
                            lit,
                            format!("broken JSON string is passed to fromJSON() at offset {offset}: {message}"),
                        );
                    }
                    JsonResult::OtherError => {}
                }
            }
            "case" if args.len().is_multiple_of(2) => {
                self.error_id(
                    "invalid-function-call",
                    n,
                    format!(
                        "case() requires an odd number of arguments (pred/value pairs + default) but got {}",
                        args.len()
                    ),
                );
            }
            _ => {}
        }

        Cow::Borrowed(&sig.ret)
    }

    fn check_func_call(&mut self, n: &ExprNode, callee: &str, args: &[ExprNode]) -> Cow<'v, ExprType> {
        // Function names are case-insensitive: toJson and toJSON are the same function
        let env = self.env;
        let Some(sigs) = env.funcs.get(&go_to_lower(callee)) else {
            let names: Vec<&str> = env.funcs.keys().map(String::as_str).collect();
            self.error_id(
                "undefined-function",
                n,
                format!("undefined function {}. available functions are {}", go_quote(callee), sorted_quotes(&names)),
            );
            return ANY;
        };

        let tys: Vec<Cow<ExprType>> = args.iter().map(|a| self.check(a)).collect();

        // Check all the overloads
        let mut errs = Vec::with_capacity(sigs.len());
        for sig in sigs {
            match check_func_signature(n, args, sig, &tys) {
                // One of the overloads fits the call
                None => return self.check_builtin_func_call(n, callee, args, sig),
                Some(e) => errs.push(e),
            }
        }

        // All of them failed. One call is one mistake, so one finding: the one of the candidate that got the
        // furthest (a wrong number of arguments is the least far), the first one of equals
        let mut best: Option<ExprError> = None;
        for e in errs {
            if best.as_ref().is_none_or(|b| overload_progress(&e) > overload_progress(b)) {
                best = Some(e);
            }
        }
        self.errs.extend(best);
        ANY
    }

    fn check_not_op(&mut self, n: &ExprNode, operand: &ExprNode) -> Cow<'v, ExprType> {
        let ty = self.check(operand);
        if !ExprType::Bool.assignable(&ty) {
            let msg = format!(
                "type of operand of ! operator {} is not assignable to type \"bool\"",
                go_quote(&ty.to_string())
            );
            self.errorf(n, msg);
        }
        Cow::Owned(ExprType::Bool)
    }

    fn check_compare_op(
        &mut self,
        n: &ExprNode,
        kind: CompareOpKind,
        left: &ExprNode,
        right: &ExprNode,
    ) -> Cow<'v, ExprType> {
        let l = self.check(left);
        let r = self.check(right);
        if !validate_compare_op_operands(kind, &l, &r) {
            let msg = format!(
                "{} value cannot be compared to {} value with {} operator",
                go_quote(&l.to_string()),
                go_quote(&r.to_string()),
                go_quote(kind.as_str())
            );
            self.errorf(n, msg);
        }
        Cow::Owned(ExprType::Bool)
    }

    /// Checks the expression assuming that its value is truthy or falsy, which narrows its type
    /// (`checkWithNarrowing`). For example `some_var && 60 || 20` is a number (#384).
    fn check_with_narrowing(&mut self, n: &ExprNode, is_truthy: bool) -> Cow<'v, ExprType> {
        match n {
            ExprNode::LogicalOp { kind, left, right } => {
                // When `l && r` is true, or `l || r` is false, its type is the type of r
                if (*kind == LogicalOpKind::And) == is_truthy {
                    self.check(left);
                    return self.check(right);
                }
                self.check_logical_op(*kind, left, right)
            }
            ExprNode::NotOp { operand, .. } => {
                // The operand is checked under the narrowing, but `!x` is a boolean whatever x is
                self.check_with_narrowing(operand, !is_truthy);
                Cow::Owned(ExprType::Bool)
            }
            _ => self.check(n),
        }
    }

    fn check_logical_op(&mut self, kind: LogicalOpKind, left: &ExprNode, right: &ExprNode) -> Cow<'v, ExprType> {
        // `l && r` is l when l is falsy, else r; `l || r` is l when l is truthy, else r
        let l = self.check_with_narrowing(left, kind == LogicalOpKind::Or).into_owned();
        let r = self.check(right).into_owned();
        Cow::Owned(l.merge(r))
    }

    fn check(&mut self, expr: &ExprNode) -> Cow<'v, ExprType> {
        if let Some(u) = self.untrusted.as_deref_mut() {
            u.on_visit_node_enter(expr);
        }
        let ty = match expr {
            ExprNode::Variable { name, .. } => self.check_variable(expr, name),
            ExprNode::Null { .. } => Cow::Owned(ExprType::Null),
            ExprNode::Bool { .. } => Cow::Owned(ExprType::Bool),
            ExprNode::String { .. } => Cow::Owned(ExprType::String),
            ExprNode::Int { .. } | ExprNode::Float { .. } => Cow::Owned(ExprType::Number),
            ExprNode::ObjectDeref { receiver, property } => self.check_object_deref(expr, receiver, property),
            ExprNode::ArrayDeref { receiver } => self.check_array_deref(expr, receiver),
            ExprNode::IndexAccess { operand, index } => self.check_index_access(expr, operand, index),
            ExprNode::FuncCall { callee, args, .. } => self.check_func_call(expr, callee, args),
            ExprNode::NotOp { operand, .. } => self.check_not_op(expr, operand),
            ExprNode::CompareOp { kind, left, right } => self.check_compare_op(expr, *kind, left, right),
            ExprNode::LogicalOp { kind, left, right } => self.check_logical_op(*kind, left, right),
        };
        // The untrusted input checker sees the nodes bottom-up
        if let Some(u) = self.untrusted.as_deref_mut() {
            u.on_visit_node_leave(expr);
        }
        ty
    }
}
