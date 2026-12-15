//! The expansion of `strategy.matrix` into combinations (matrix.go).

use std::collections::BTreeMap;

use jactionlint_expr::eval::{Env, Value};
use jactionlint_workflow::ast::{Matrix, MatrixCombination, Str};

use crate::value::{equal_value, format_scalar, match_value, raw_to_value, value_text};

/// `combo`: one combination of a matrix: the values that `matrix.*` holds in the job. `keys` keeps the order in which
/// the workflow declares them (the rows first, then the keys that an include entry adds), which is the order of the
/// values in the default job name.
#[derive(Debug, Clone, Default)]
pub struct Combo {
    pub keys: Vec<String>,
    pub values: BTreeMap<String, Value>,
}

impl Combo {
    fn set(&mut self, k: &str, v: Value) {
        if !self.values.contains_key(k) {
            self.keys.push(k.to_string());
        }
        self.values.insert(k.to_string(), v);
    }

    /// `nameValues`: the scalar values of the combination, which is what GitHub puts in the default name of a job.
    pub fn name_values(&self) -> Vec<String> {
        self.keys.iter().filter_map(|k| self.values.get(k).and_then(format_scalar)).collect()
    }
}

type Kv = (String, Value);

struct RowSpec {
    name: String,
    vals: Vec<Value>,
}

/// `matrixSpec`: a matrix with every expression resolved.
#[derive(Default)]
struct MatrixSpec {
    rows: Vec<RowSpec>,
    include: Vec<Vec<Kv>>,
    exclude: Vec<Vec<Kv>>,
}

fn sorted_kv(m: &BTreeMap<String, Value>) -> Vec<Kv> {
    m.iter().map(|(k, v)| (k.clone(), v.clone())).collect()
}

fn assigns_of(c: &MatrixCombination) -> Vec<Kv> {
    c.assigns.iter().flatten().map(|(_, a)| (a.key.value.clone(), raw_to_value(&a.value))).collect()
}

/// What a resolver says of an expression: not known yet (`None`), or its value or the error of evaluating it.
pub type Resolved = Option<Result<Value, String>>;

/// `resolver`: evaluates the expressions of a matrix. `None` when nothing can be evaluated.
pub type Resolver<'a> = Option<&'a dyn Fn(&Str) -> Resolved>;

/// `envResolver`.
pub fn env_resolver(env: &Env) -> impl Fn(&Str) -> Resolved + '_ {
    move |s: &Str| {
        if !env.can_eval(&s.value) {
            return None;
        }
        Some(env.value_of(&s.value).map_err(|e| e.to_string()))
    }
}

fn as_list(v: &Value) -> Result<Vec<Value>, String> {
    match v {
        Value::Array(a) => Ok(a.to_vec()),
        Value::Null => Ok(Vec::new()),
        _ => Err(format!("expected a list, got {}", value_text(v))),
    }
}

fn as_entries(v: &Value) -> Result<Vec<Vec<Kv>>, String> {
    let mut out = Vec::new();
    for e in as_list(v)? {
        let Value::Object(m) = &e else {
            return Err(format!("expected a list of mappings, got {}", value_text(&e)));
        };
        out.push(sorted_kv(m));
    }
    Ok(out)
}

fn spec_from_map(m: &BTreeMap<String, Value>) -> Result<MatrixSpec, String> {
    let mut sp = MatrixSpec::default();
    for (k, v) in m {
        let r = match crate::util::lower(k).as_str() {
            "include" => as_entries(v).map(|e| sp.include = e),
            "exclude" => as_entries(v).map(|e| sp.exclude = e),
            _ => {
                let r = as_list(v);
                sp.rows.push(RowSpec { name: k.clone(), vals: r.as_ref().cloned().unwrap_or_default() });
                r.map(|_| ())
            }
        };
        r.map_err(|e| format!("matrix {k}: {e}"))?;
    }
    Ok(sp)
}

/// The outcome of [`spec_of`]: a spec, or the source of an expression that cannot be resolved yet (with the error of
/// evaluating it, if it was evaluated).
enum SpecOf {
    Spec(MatrixSpec),
    Dynamic(String, Option<String>),
    Err(String),
}

/// `specOf`: resolves a matrix of the workflow.
fn spec_of(m: &Matrix, res: Resolver) -> SpecOf {
    let resolve = |s: &Str| -> Resolved { res.and_then(|r| r(s)) };
    let dynamic = |s: &Str, r: Resolved| -> Result<Value, SpecOf> {
        match r {
            None => Err(SpecOf::Dynamic(s.value.clone(), None)),
            Some(Err(e)) => Err(SpecOf::Dynamic(s.value.clone(), Some(e))),
            Some(Ok(v)) => Ok(v),
        }
    };
    if let Some(e) = &m.expression {
        let v = match dynamic(e, resolve(e)) {
            Ok(v) => v,
            Err(d) => return d,
        };
        let Value::Object(mm) = &v else {
            return SpecOf::Err(format!(
                "matrix: the expression {} is not a mapping",
                crate::util::trim_space(&e.value)
            ));
        };
        return match spec_from_map(mm) {
            Ok(sp) => SpecOf::Spec(sp),
            Err(e) => SpecOf::Err(e),
        };
    }
    let mut sp = MatrixSpec::default();
    for (key, r) in m.rows.iter().flatten() {
        let name = r.name.as_ref().map_or_else(|| key.clone(), |n| n.value.clone());
        if let Some(e) = &r.expression {
            let v = match dynamic(e, resolve(e)) {
                Ok(v) => v,
                Err(d) => return d,
            };
            match as_list(&v) {
                Ok(vals) => sp.rows.push(RowSpec { name, vals }),
                Err(err) => return SpecOf::Err(format!("matrix {name}: {err}")),
            }
            continue;
        }
        sp.rows.push(RowSpec { name, vals: r.values.iter().map(raw_to_value).collect() });
    }
    for (side, is_include) in [(&m.include, true), (&m.exclude, false)] {
        let Some(c) = side else { continue };
        let n = if is_include { "include" } else { "exclude" };
        let dst = if is_include { &mut sp.include } else { &mut sp.exclude };
        if let Some(e) = &c.expression {
            let v = match dynamic(e, resolve(e)) {
                Ok(v) => v,
                Err(d) => return d,
            };
            match as_entries(&v) {
                Ok(es) => *dst = es,
                Err(err) => return SpecOf::Err(format!("matrix {n}: {err}")),
            }
            continue;
        }
        for comb in &c.combinations {
            if let Some(e) = &comb.expression {
                let v = match dynamic(e, resolve(e)) {
                    Ok(v) => v,
                    Err(d) => return d,
                };
                match as_entries(&Value::array(vec![v])) {
                    Ok(es) => dst.extend(es),
                    Err(err) => return SpecOf::Err(format!("matrix {n}: {err}")),
                }
                continue;
            }
            dst.push(assigns_of(comb));
        }
    }
    SpecOf::Spec(sp)
}

/// What [`expand_matrix`] gives.
pub enum Expanded {
    Combos(Vec<Combo>),
    /// The source of an expression when the matrix cannot be known yet (a fromJSON of a job output).
    Dynamic(String),
    /// The matrix cannot be built. The source of the expression is set when it is one that was evaluated.
    Err {
        dynamic: String,
        err: String,
    },
}

/// `expandMatrix`: the combinations that a strategy.matrix produces, the way the runner builds them: the product of
/// the rows, minus the combinations which an exclude entry matches, then every include entry.
pub fn expand_matrix(m: Option<&Matrix>, res: Resolver) -> Expanded {
    let Some(m) = m else {
        return Expanded::Combos(vec![Combo::default()]);
    };
    match spec_of(m, res) {
        SpecOf::Spec(sp) => Expanded::Combos(sp.expand()),
        SpecOf::Dynamic(d, None) => Expanded::Dynamic(d),
        SpecOf::Dynamic(d, Some(err)) => Expanded::Err { dynamic: d, err },
        SpecOf::Err(err) => Expanded::Err { dynamic: String::new(), err },
    }
}

impl MatrixSpec {
    fn expand(&self) -> Vec<Combo> {
        let original: Vec<&str> = self.rows.iter().map(|r| r.name.as_str()).collect();
        let mut combos = product(&self.rows);
        if !self.exclude.is_empty() {
            combos.retain(|c| !self.exclude.iter().any(|x| excludes(c, x)));
        }
        // An include entry joins the combinations of the rows, never the ones that other include entries made.
        let base = combos.len();
        for es in &self.include {
            let mut added = false;
            for c in combos.iter_mut().take(base) {
                let ok = es.iter().all(|(k, v)| {
                    !original.contains(&k.as_str()) || equal_value(c.values.get(k).unwrap_or(&Value::Null), v)
                });
                if !ok {
                    continue;
                }
                added = true;
                for (k, v) in es {
                    if !original.contains(&k.as_str()) {
                        c.set(k, v.clone());
                    }
                }
            }
            if !added {
                let mut c = Combo::default();
                for (k, v) in es {
                    c.set(k, v.clone());
                }
                combos.push(c);
            }
        }
        combos
    }
}

fn product(rows: &[RowSpec]) -> Vec<Combo> {
    if rows.is_empty() {
        return Vec::new();
    }
    let mut out = vec![Combo::default()];
    for r in rows {
        let mut next = Vec::new();
        for c in &out {
            for v in &r.vals {
                let mut n = c.clone();
                n.set(&r.name, v.clone());
                next.push(n);
            }
        }
        out = next;
    }
    out
}

fn excludes(c: &Combo, x: &[Kv]) -> bool {
    if x.is_empty() {
        return false;
    }
    x.iter().all(|(k, v)| c.values.get(k).is_some_and(|have| match_value(have, v)))
}
