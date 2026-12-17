//! The evaluator of the expressions of a workflow (the text inside `${{ }}`), with the coercion rules of GitHub
//! Actions: the port of internal/runner/eval, which `jactionlint run` uses to evaluate conditions, matrices and the
//! inputs of steps.
//!
//! ```
//! use jactionlint_expr::eval::{Env, Value, to_string};
//!
//! let mut env = Env::default();
//! env.contexts.insert("matrix".into(), Value::object_from([("os", "ubuntu")]));
//! assert_eq!(env.interpolate("os: ${{ matrix.OS }}").unwrap(), "os: ubuntu");
//! assert_eq!(to_string(&env.eval("format('{0}', 1e21)").unwrap()), "1E+21");
//! assert!(env.condition("matrix.os == 'UBUNTU'").unwrap());
//! ```

mod json;
mod template;
mod value;
mod walk;

#[cfg(test)]
mod tests;

use std::collections::BTreeMap;
use std::fmt;
use std::sync::Arc;

use jactionlint_core::gofmt::{go_atoi, go_equal_fold, go_quote, go_to_lower};

use crate::ast::{CompareOpKind, ExprNode, LogicalOpKind};
use crate::lexer::ExprLexer;
use crate::parser::ExprParser;

pub use json::from_json;
pub use template::has_expr;
pub use value::{Value, compare, equal, format_number, to_json, to_number, to_string, truthy};
pub use walk::{contexts, refs, string_contexts};

/// What answers the status functions (`success`, `failure`, `always`, `cancelled`).
pub type StatusFn = Arc<dyn Fn(&str) -> bool + Send + Sync>;

/// What implements `hashFiles()`: the patterns in, the hash or the text of an error out.
pub type HashFilesFn = Arc<dyn Fn(&[String]) -> Result<String, String> + Send + Sync>;

/// What an expression can see (`Env`).
#[derive(Clone, Default)]
pub struct Env {
    /// The contexts by name (github, env, vars, secrets, matrix, needs, steps, job, runner, inputs, strategy). Names
    /// are matched without regard to case.
    pub contexts: BTreeMap<String, Value>,
    /// Answers the status functions; the name is one of success, failure, always, cancelled. When `None`, success()
    /// and always() are true and failure() and cancelled() are false.
    pub status: Option<StatusFn>,
    /// Implements hashFiles(). When `None` the function is an error.
    pub hash_files: Option<HashFilesFn>,
}

impl fmt::Debug for Env {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("Env")
            .field("contexts", &self.contexts)
            .field("status", &self.status.is_some())
            .field("hash_files", &self.hash_files.is_some())
            .finish()
    }
}

/// An error of evaluating an expression.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct EvalError {
    /// The source of the expression.
    pub expr: String,
    pub msg: String,
}

impl fmt::Display for EvalError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "expression {}: {}", go_quote(&self.expr), self.msg)
    }
}

impl std::error::Error for EvalError {}

fn fail<T>(src: &str, msg: impl Into<String>) -> Result<T, EvalError> {
    Err(EvalError { expr: src.to_string(), msg: msg.into() })
}

/// `Parse`: the syntax tree of the text of an expression (without `${{ }}`).
pub fn parse(expr: &str) -> Result<ExprNode, EvalError> {
    let src = format!("{expr}}}}}");
    let mut lexer = ExprLexer::new(&src);
    ExprParser::new().parse(&mut lexer).map_err(|e| EvalError { expr: expr.to_string(), msg: e.message })
}

/// The values selected by `a.*` so far (`filtered`), which a following `.prop` or `[i]` maps over.
struct Filtered {
    items: Vec<Value>,
    /// The Go slice is nil, which only `.*` of an empty array makes (see `value::NIL`).
    nil: bool,
}

impl Filtered {
    fn new() -> Filtered {
        Filtered { items: Vec::new(), nil: false }
    }

    fn into_value(self) -> Value {
        if self.items.is_empty() && self.nil { Value::Array(value::NIL.clone()) } else { Value::array(self.items) }
    }
}

/// The result of evaluating a node: a value, or the filtered values of an object filter.
enum Ev {
    V(Value),
    F(Filtered),
}

/// `lookup`: the value of the key, matched exactly first and then without regard to case.
fn lookup<'a>(m: &'a BTreeMap<String, Value>, key: &str) -> Option<&'a Value> {
    m.get(key).or_else(|| m.iter().find(|(k, _)| go_equal_fold(k, key)).map(|(_, v)| v))
}

fn property(recv: Ev, name: &str) -> Ev {
    match recv {
        Ev::V(Value::Object(ref m)) => Ev::V(lookup(m, name).cloned().unwrap_or(Value::Null)),
        Ev::F(f) => {
            let mut out = Filtered::new();
            for item in &f.items {
                if let Value::Object(m) = item
                    && let Some(v) = lookup(m, name)
                {
                    out.items.push(v.clone());
                }
            }
            Ev::F(out)
        }
        Ev::V(_) => Ev::V(Value::Null),
    }
}

fn star(v: Value) -> Filtered {
    match &v {
        // append([]any(nil), v...) is nil when v is empty
        Value::Array(a) => Filtered { items: a.to_vec(), nil: a.is_empty() },
        // GitHub orders the values of an object by key for a stable result
        Value::Object(m) => Filtered { items: m.values().cloned().collect(), nil: false },
        _ => Filtered::new(),
    }
}

fn index(recv: Ev, idx: &Value) -> Ev {
    match recv {
        Ev::V(v) => Ev::V(index_value(&v, idx)),
        Ev::F(f) => {
            let mut out = Filtered::new();
            for item in &f.items {
                let v = index_value(item, idx);
                if !v.is_null() {
                    out.items.push(v);
                }
            }
            Ev::F(out)
        }
    }
}

fn index_value(recv: &Value, idx: &Value) -> Value {
    match recv {
        Value::Array(a) => {
            let f = match idx {
                Value::Number(f) => *f,
                Value::String(s) => value::parse_number(s),
                _ => return Value::Null,
            };
            if f.is_nan() || f != f.trunc() || f < 0.0 || f >= a.len() as f64 {
                return Value::Null;
            }
            a[f as usize].clone()
        }
        Value::Object(m) => match idx {
            Value::String(s) => lookup(m, s).cloned().unwrap_or(Value::Null),
            _ => Value::Null,
        },
        _ => Value::Null,
    }
}

/// `Format`, which implements `format()`: `{N}` takes argument N, `{{` and `}}` are literal braces.
pub fn format(f: &str, args: &[Value]) -> Result<String, String> {
    let b = f.as_bytes();
    let mut out: Vec<u8> = Vec::with_capacity(f.len());
    let mut i = 0;
    while i < b.len() {
        match b[i] {
            b'{' => {
                if i + 1 < b.len() && b[i + 1] == b'{' {
                    out.push(b'{');
                    i += 2;
                    continue;
                }
                let Some(end) = f[i..].find('}') else {
                    return Err("format: unterminated { in the format string".to_string());
                };
                let spec = &f[i + 1..i + end];
                let n = match go_atoi(spec) {
                    Ok(n) if n >= 0 => n,
                    _ => return Err(format!("format: invalid placeholder {{{spec}}}")),
                };
                if n >= args.len() as i64 {
                    return Err(format!(
                        "format: the format string uses {{{n}}} but has only {} argument(s)",
                        args.len()
                    ));
                }
                out.extend_from_slice(to_string(&args[n as usize]).as_bytes());
                i += end + 1;
            }
            b'}' => {
                if i + 1 < b.len() && b[i + 1] == b'}' {
                    out.push(b'}');
                    i += 2;
                    continue;
                }
                return Err("format: unmatched } in the format string".to_string());
            }
            c => {
                out.push(c);
                i += 1;
            }
        }
    }
    Ok(String::from_utf8(out).unwrap_or_else(|e| String::from_utf8_lossy(e.as_bytes()).into_owned()))
}

impl Env {
    /// `Eval`: the value of the text of an expression.
    pub fn eval(&self, expr: &str) -> Result<Value, EvalError> {
        let n = parse(expr)?;
        self.eval_node(&n, expr)
    }

    /// `EvalNode`: the value of a parsed expression. `src` is for error messages.
    pub fn eval_node(&self, n: &ExprNode, src: &str) -> Result<Value, EvalError> {
        Ok(match self.ev(n, src)? {
            Ev::V(v) => v,
            Ev::F(f) if f.nil && f.items.is_empty() || value::has_non_finite(&f.items) => {
                Value::Array(value::TOP_NIL.clone())
            }
            Ev::F(f) => f.into_value(),
        })
    }

    /// `value`: evaluates and turns filtered values into a plain array.
    fn value(&self, n: &ExprNode, src: &str) -> Result<Value, EvalError> {
        Ok(match self.ev(n, src)? {
            Ev::V(v) => v,
            Ev::F(f) => f.into_value(),
        })
    }

    fn ev(&self, n: &ExprNode, src: &str) -> Result<Ev, EvalError> {
        Ok(Ev::V(match n {
            ExprNode::Null { .. } => Value::Null,
            ExprNode::Bool { value, .. } => Value::Bool(*value),
            ExprNode::Int { value, .. } => Value::Number(*value as f64),
            ExprNode::Float { value, .. } => Value::Number(*value),
            ExprNode::String { value, .. } => Value::String(value.clone()),
            ExprNode::Variable { name, .. } => self.context(name),
            ExprNode::NotOp { operand, .. } => Value::Bool(!truthy(&self.value(operand, src)?)),
            ExprNode::CompareOp { kind, left, right } => {
                let (l, r) = (self.value(left, src)?, self.value(right, src)?);
                Value::Bool(match kind {
                    CompareOpKind::Eq => equal(&l, &r),
                    CompareOpKind::NotEq => !equal(&l, &r),
                    _ => match compare(&l, &r) {
                        None => false,
                        Some(c) => match kind {
                            CompareOpKind::Less => c.is_lt(),
                            CompareOpKind::LessEq => c.is_le(),
                            CompareOpKind::Greater => c.is_gt(),
                            _ => c.is_ge(),
                        },
                    },
                })
            }
            ExprNode::LogicalOp { kind, left, right } => {
                let l = self.value(left, src)?;
                let short = match kind {
                    LogicalOpKind::And => !truthy(&l),
                    LogicalOpKind::Or => truthy(&l),
                };
                if short { l } else { self.value(right, src)? }
            }
            ExprNode::ObjectDeref { receiver, property: name } => return Ok(property(self.ev(receiver, src)?, name)),
            ExprNode::ArrayDeref { receiver } => return Ok(Ev::F(star(self.value(receiver, src)?))),
            ExprNode::IndexAccess { operand, index: idx } => {
                let recv = self.ev(operand, src)?;
                return Ok(index(recv, &self.value(idx, src)?));
            }
            ExprNode::FuncCall { callee, args, .. } => self.call(callee, args, src)?,
        }))
    }

    /// `context`: the value of a context, by a name matched without regard to case.
    fn context(&self, name: &str) -> Value {
        self.contexts.iter().find(|(k, _)| go_equal_fold(k, name)).map(|(_, v)| v.clone()).unwrap_or(Value::Null)
    }

    fn status(&self, name: &str) -> bool {
        match &self.status {
            Some(f) => f(name),
            None => name == "success" || name == "always",
        }
    }

    fn call(&self, callee: &str, arg_nodes: &[ExprNode], src: &str) -> Result<Value, EvalError> {
        let name = go_to_lower(callee);
        let mut args = Vec::with_capacity(arg_nodes.len());
        for a in arg_nodes {
            args.push(self.value(a, src)?);
        }
        let need = |min: usize, max: Option<usize>| {
            if args.len() < min || max.is_some_and(|m| args.len() > m) {
                return fail(src, format!("wrong number of arguments for {callee}(): got {}", args.len()));
            }
            Ok(())
        };
        let lower = |v: &Value| go_to_lower(&to_string(v));
        Ok(match name.as_str() {
            "success" | "failure" | "always" | "cancelled" => {
                need(0, Some(0))?;
                Value::Bool(self.status(&name))
            }
            "contains" => {
                need(2, Some(2))?;
                Value::Bool(match &args[0] {
                    Value::Array(a) => a.iter().any(|el| equal(el, &args[1])),
                    Value::Object(_) => false,
                    _ => lower(&args[0]).contains(&lower(&args[1])),
                })
            }
            "startswith" => {
                need(2, Some(2))?;
                Value::Bool(lower(&args[0]).starts_with(&lower(&args[1])))
            }
            "endswith" => {
                need(2, Some(2))?;
                Value::Bool(lower(&args[0]).ends_with(&lower(&args[1])))
            }
            "format" => {
                need(1, None)?;
                match format(&to_string(&args[0]), &args[1..]) {
                    Ok(s) => Value::String(s),
                    Err(e) => return fail(src, e),
                }
            }
            "join" => {
                need(1, Some(2))?;
                let sep = if args.len() == 2 { to_string(&args[1]) } else { ",".to_string() };
                Value::String(match &args[0] {
                    Value::Array(a) => a.iter().map(to_string).collect::<Vec<_>>().join(&sep),
                    Value::Object(_) => String::new(),
                    v => to_string(v),
                })
            }
            "tojson" => {
                need(1, Some(1))?;
                Value::String(to_json(&args[0]))
            }
            "fromjson" => {
                need(1, Some(1))?;
                match from_json(&to_string(&args[0])) {
                    Ok(v) => v,
                    Err(e) => return fail(src, format!("fromJSON: {e}")),
                }
            }
            "hashfiles" => {
                need(1, None)?;
                let Some(h) = &self.hash_files else {
                    return fail(src, "hashFiles() is not available here");
                };
                let pats: Vec<String> = args.iter().map(to_string).collect();
                match h(&pats) {
                    Ok(s) => Value::String(s),
                    Err(e) => return fail(src, format!("hashFiles: {e}")),
                }
            }
            _ => return fail(src, format!("unknown function {}", go_quote(callee))),
        })
    }

    /// `CanEval`: whether every context that the expressions of the string read is defined in the environment, so
    /// that evaluating it would not silently read null from a context that exists only at run time.
    pub fn can_eval(&self, s: &str) -> bool {
        let Ok(names) = string_contexts(s) else { return false };
        names.iter().all(|n| self.contexts.keys().any(|k| go_equal_fold(k, n)))
    }
}
