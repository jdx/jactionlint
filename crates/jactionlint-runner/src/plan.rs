//! The plan of a run (plan.go): the jobs of a workflow in the order of their needs, with the cells their matrices
//! expand to.

use std::collections::BTreeMap;
use std::sync::Arc;

use jactionlint_expr::eval::{self, Env, Value};
use jactionlint_workflow::ast::{Job, Matrix, Str, Workflow};

use crate::matrix::{Combo, Expanded, env_resolver, expand_matrix};
use crate::value::{format_scalar, value_text};

/// `Cell`: one run of a job: a job without a matrix has one, a matrix job has one per combination.
#[derive(Debug, Clone, Default)]
pub struct Cell {
    /// The name that the job gets on GitHub when it does not set name: the ID, then the scalar matrix values.
    pub name: String,
    /// The matrix values (`None` for a job without a matrix).
    pub matrix: Option<BTreeMap<String, Value>>,
    /// The order of the keys of `matrix`.
    pub keys: Vec<String>,
    /// The name of the job in the cell when the workflow sets name: and the expressions in it are known.
    pub display: String,
    /// The result of the job's if: when it can be decided before the run.
    pub if_: Option<bool>,
    /// The runs-on of the job in the cell with its expressions evaluated ("" when it is not known).
    pub runs_on: String,
}

/// `PlannedJob`: a job of the workflow with the cells it expands to.
#[derive(Debug, Clone)]
pub struct PlannedJob {
    pub id: String,
    pub job: Arc<Job>,
    pub needs: Vec<String>,
    /// 1 for a job without needs and one more than the deepest need otherwise.
    pub stage: usize,
    /// False for a job that -j left out together with everything it does not depend on.
    pub selected: bool,
    pub cells: Vec<Arc<Cell>>,
    /// The source of the matrix expression when the cells depend on data that exists only at run time.
    pub dynamic: String,
}

/// `Plan`: the order in which the jobs of one workflow run.
#[derive(Debug, Clone)]
pub struct Plan {
    pub workflow: Arc<Workflow>,
    pub path: String,
    /// In dependency order; jobs of one stage keep the order of the file.
    pub jobs: Vec<Arc<PlannedJob>>,
}

impl Plan {
    /// `Job`: the planned job with the ID, case-insensitively like GitHub.
    pub fn job(&self, id: &str) -> Option<&Arc<PlannedJob>> {
        self.jobs.iter().find(|j| crate::util::equal_fold(&j.id, id))
    }
}

/// The matrix of a job, with `strategy: ${{ }}` turned into the expression of the matrix inside it.
pub(crate) fn job_matrix(j: &Job) -> Option<Matrix> {
    let s = j.strategy.as_ref()?;
    if let Some(e) = &s.expression {
        return Some(Matrix { expression: Some(strategy_matrix_expr(e)), ..Matrix::default() });
    }
    s.matrix.clone()
}

/// `BuildPlan`: expands the matrices, orders the jobs by needs and marks the ones that `only` (all jobs when empty)
/// and their dependencies select. `env`, when given, resolves the expressions that only need contexts it has.
pub fn build_plan(w: Arc<Workflow>, path: &str, only: &[String], env: Option<&Env>) -> Result<Plan, String> {
    let mut jobs: Vec<PlannedJob> = Vec::new();
    for j in w.jobs.iter().flat_map(|m| m.values()) {
        let id = j.id.value.clone();
        let mut pj = PlannedJob {
            id: id.clone(),
            job: Arc::new(j.clone()),
            needs: j.needs.iter().flatten().map(|n| n.value.clone()).collect(),
            stage: 0,
            selected: false,
            cells: Vec::new(),
            dynamic: String::new(),
        };
        let m = job_matrix(j);
        let resolver = env.map(env_resolver);
        let res: crate::matrix::Resolver = resolver.as_ref().map(|r| r as &dyn Fn(&Str) -> crate::matrix::Resolved);
        let combos = match expand_matrix(m.as_ref(), res) {
            Expanded::Combos(c) => c,
            Expanded::Dynamic(d) => {
                pj.dynamic = d;
                Vec::new()
            }
            // What cannot be evaluated now (an input that was not given, a value of the wrong kind) is reported when
            // the job's turn comes, not as a failure of the whole plan.
            Expanded::Err { err, .. } => {
                pj.dynamic = format!("cannot be evaluated yet: {err}");
                Vec::new()
            }
        };
        for c in &combos {
            let mut cell = new_cell(&pj.id, m.is_some(), c);
            cell.display = display_name(env, j, &cell);
            cell.if_ = eval_if(env, j, &cell);
            cell.runs_on = eval_runs_on(env, j, &cell);
            pj.cells.push(Arc::new(cell));
        }
        jobs.push(pj);
    }
    // sort.SliceStable by the position of the job; the map of the parser keeps the order of the file already
    jobs.sort_by_key(|j| j.job.pos);

    let find =
        |jobs: &[PlannedJob], id: &str| jobs.iter().position(|j| crate::util::lower(&j.id) == crate::util::lower(id));
    for pj in &jobs {
        for n in &pj.needs {
            if find(&jobs, n).is_none() {
                return Err(format!(
                    "job {} needs {}, which is not a job of the workflow",
                    jactionlint_core::gofmt::go_quote(&pj.id),
                    jactionlint_core::gofmt::go_quote(n)
                ));
            }
        }
    }

    // Stage by depth with cycle detection.
    let mut state = vec![0u8; jobs.len()];
    fn visit(i: usize, jobs: &mut [PlannedJob], state: &mut [u8], trail: &mut Vec<String>) -> Result<(), String> {
        match state[i] {
            2 => return Ok(()),
            1 => {
                let mut t = trail.clone();
                t.push(jobs[i].id.clone());
                return Err(format!("jobs form a cycle through needs: {}", t.join(" -> ")));
            }
            _ => {}
        }
        state[i] = 1;
        jobs[i].stage = 1;
        for n in jobs[i].needs.clone() {
            let d = jobs.iter().position(|j| crate::util::lower(&j.id) == crate::util::lower(&n)).unwrap_or(i);
            trail.push(jobs[i].id.clone());
            let r = visit(d, jobs, state, trail);
            trail.pop();
            r?;
            if jobs[d].stage + 1 > jobs[i].stage {
                jobs[i].stage = jobs[d].stage + 1;
            }
        }
        state[i] = 2;
        Ok(())
    }
    for i in 0..jobs.len() {
        visit(i, &mut jobs, &mut state, &mut Vec::new())?;
    }
    jobs.sort_by_key(|j| j.stage);

    if only.is_empty() {
        for pj in &mut jobs {
            pj.selected = true;
        }
    } else {
        fn mark(i: usize, jobs: &mut [PlannedJob]) {
            if jobs[i].selected {
                return;
            }
            jobs[i].selected = true;
            for n in jobs[i].needs.clone() {
                if let Some(d) = jobs.iter().position(|j| crate::util::lower(&j.id) == crate::util::lower(&n)) {
                    mark(d, jobs);
                }
            }
        }
        for id in only {
            let Some(i) = find(&jobs, id) else {
                let ids: Vec<&str> = jobs.iter().map(|j| j.id.as_str()).collect();
                return Err(format!(
                    "the workflow has no job {} (jobs: {})",
                    jactionlint_core::gofmt::go_quote(id),
                    ids.join(", ")
                ));
            };
            mark(i, &mut jobs);
        }
    }
    Ok(Plan { workflow: w, path: path.to_string(), jobs: jobs.into_iter().map(Arc::new).collect() })
}

/// `newCell`.
pub(crate) fn new_cell(id: &str, has_matrix: bool, c: &Combo) -> Cell {
    let mut cell = Cell { name: id.to_string(), ..Cell::default() };
    if !has_matrix {
        return cell;
    }
    cell.matrix = Some(c.values.clone());
    cell.keys = c.keys.clone();
    let vs = c.name_values();
    if !vs.is_empty() {
        cell.name = format!("{id} ({})", vs.join(", "));
    }
    cell
}

impl Cell {
    /// `detail`: describes the matrix values that the name does not show (mappings and lists), so that cells with
    /// the same name can be told apart.
    pub fn detail(&self) -> String {
        let m = self.matrix.clone().unwrap_or_default();
        let get = |k: &String| m.get(k).cloned().unwrap_or(Value::Null);
        if !self.keys.iter().any(|k| format_scalar(&get(k)).is_none()) {
            return String::new();
        }
        let parts: Vec<String> = self.keys.iter().map(|k| format!("{k}={}", value_text(&get(k)))).collect();
        format!("  [{}]", parts.join(" "))
    }

    /// `jobName`.
    pub fn job_name(&self) -> &str {
        if self.display.is_empty() { &self.name } else { &self.display }
    }

    /// The matrix context of the cell.
    pub fn matrix_value(&self) -> Value {
        Value::object(self.matrix.clone().unwrap_or_default())
    }
}

/// `strategyMatrixExpr`: turns `strategy: ${{ fromJSON(x) }}` into the expression of the matrix inside it.
pub(crate) fn strategy_matrix_expr(s: &Str) -> Str {
    let mut inner = s.clone();
    let t = crate::util::trim_space(&s.value);
    let t = t.strip_prefix("${{").unwrap_or(t);
    let t = t.strip_suffix("}}").unwrap_or(t);
    inner.value = format!("${{{{ ({t}).matrix }}}}");
    inner
}

/// `displayName`: the name: of a job in a cell; "" when the job has no name or an expression in it needs data that
/// does not exist yet.
fn display_name(env: Option<&Env>, j: &Job, c: &Cell) -> String {
    let Some(name) = &j.name else { return String::new() };
    let Some(env) = env else { return name.value.clone() };
    if !eval::has_expr(&name.value) {
        return name.value.clone();
    }
    let e = cell_env(env, c);
    if !e.can_eval(&name.value) {
        return String::new();
    }
    e.interpolate(&name.value).unwrap_or_default()
}

/// `cellEnv`: env with the matrix context of the cell.
pub(crate) fn cell_env(env: &Env, c: &Cell) -> Env {
    let mut e = env.clone();
    e.contexts.insert("matrix".to_string(), c.matrix_value());
    e
}

/// `evalIf`.
fn eval_if(env: Option<&Env>, j: &Job, c: &Cell) -> Option<bool> {
    let env = env?;
    let cond = j.if_.as_ref()?;
    let mut e = cell_env(env, c);
    // A condition is written with or without ${{ }}; look at the contexts of the expression either way.
    let cs = eval::string_contexts(&if_source(&cond.value)).ok()?;
    for n in &cs {
        if !e.contexts.keys().any(|k| crate::util::equal_fold(k, n)) {
            return None; // reads needs, steps or another context that exists only during the run
        }
    }
    // With needs, the status of the job is not known before they ran: the answer counts only when it is the same
    // whether they succeed, one fails or the run is cancelled.
    let statuses: &[&str] = if j.needs.as_ref().is_some_and(|n| !n.is_empty()) {
        &["success", "failure", "cancelled"]
    } else {
        &["success"]
    };
    let mut result: Option<bool> = None;
    for st in statuses {
        let st = st.to_string();
        e.status = Some(Arc::new(move |name: &str| name == "always" || name == st));
        let v = e.condition(&cond.value).ok()?;
        if result.is_some_and(|r| r != v) {
            return None;
        }
        result = Some(v);
    }
    result
}

/// The labels of runs-on with their expressions evaluated, or `None` when one cannot be evaluated yet.
fn eval_runs_on(env: Option<&Env>, j: &Job, c: &Cell) -> String {
    let (Some(env), Some(ro)) = (env, &j.runs_on) else { return String::new() };
    let e = cell_env(env, c);
    let mut parts: Vec<String> = Vec::new();
    if let Some(le) = &ro.labels_expr {
        if !e.can_eval(&le.value) {
            return String::new();
        }
        let Ok(v) = e.value_of(&le.value) else { return String::new() };
        match &v {
            Value::Array(l) => parts.extend(l.iter().map(eval::to_string)),
            v => parts.push(eval::to_string(v)),
        }
        return parts.join(", ");
    }
    for l in ro.labels.iter().flatten() {
        if !e.can_eval(&l.value) {
            return String::new();
        }
        let Ok(s) = e.interpolate(&l.value) else { return String::new() };
        parts.push(s);
    }
    parts.join(", ")
}

/// `ifSource`: wraps a condition that is written without ${{ }} so that its expressions can be found.
pub(crate) fn if_source(v: &str) -> String {
    let t = crate::util::trim_space(v);
    if !eval::has_expr(t) {
        return format!("${{{{ {t} }}}}");
    }
    t.to_string()
}

#[cfg(test)]
mod tests {
    use super::*;

    fn parse(src: &str) -> Arc<Workflow> {
        Arc::new(jactionlint_workflow::parse(src).0.expect("a workflow"))
    }

    /// `planOf`.
    fn plan_of(src: &str, only: &[&str]) -> Plan {
        let (w, errs) = jactionlint_workflow::parse(src);
        assert!(errs.is_empty(), "parse: {}", errs[0]);
        let only: Vec<String> = only.iter().map(|s| s.to_string()).collect();
        build_plan(Arc::new(w.unwrap()), "test.yml", &only, None).unwrap()
    }

    fn cell_names(pj: &PlannedJob) -> Vec<String> {
        pj.cells.iter().map(|c| c.name.clone()).collect()
    }

    /// `TestMatrixExpansion`.
    #[test]
    fn matrix_expansion() {
        let tests: &[(&str, &str, &[&str])] = &[
            (
                "product keeps declaration order",
                "os: [ubuntu, macos]\n        node: [18, 20]",
                &["j (ubuntu, 18)", "j (ubuntu, 20)", "j (macos, 18)", "j (macos, 20)"],
            ),
            (
                "exclude removes matching combinations",
                "os: [ubuntu, macos]\n        node: [18, 20]\n        exclude:\n          - os: macos\n            node: 18",
                &["j (ubuntu, 18)", "j (ubuntu, 20)", "j (macos, 20)"],
            ),
            (
                "exclude with a subset of keys",
                "os: [ubuntu, macos]\n        node: [18, 20]\n        exclude:\n          - os: macos",
                &["j (ubuntu, 18)", "j (ubuntu, 20)"],
            ),
            (
                "exclude compares strings without case",
                "os: [Ubuntu, macos]\n        exclude:\n          - os: ubuntu",
                &["j (macos)"],
            ),
            (
                "include adds to every combination it does not overwrite",
                "os: [ubuntu, macos]\n        include:\n          - os: ubuntu\n            experimental: true",
                &["j (ubuntu, true)", "j (macos)"],
            ),
            (
                "include that overwrites an original value makes a new combination",
                "os: [ubuntu]\n        node: [18]\n        include:\n          - os: ubuntu\n            node: 22",
                &["j (ubuntu, 18)", "j (ubuntu, 22)"],
            ),
            (
                "include without original keys joins every combination",
                "os: [ubuntu, macos]\n        include:\n          - color: green",
                &["j (ubuntu, green)", "j (macos, green)"],
            ),
            (
                "include only: each entry is a job",
                "include:\n          - flavor: scratch\n          - flavor: debian",
                &["j (scratch)", "j (debian)"],
            ),
            (
                "added values can be overwritten by a later include",
                "os: [ubuntu]\n        include:\n          - os: ubuntu\n            color: green\n          - os: ubuntu\n            color: red",
                &["j (ubuntu, red)"],
            ),
            (
                "exclude runs before include",
                "os: [ubuntu, macos]\n        exclude:\n          - os: macos\n        include:\n          - os: macos\n            extra: yes-please",
                &["j (ubuntu)", "j (macos, yes-please)"],
            ),
            (
                "numbers print like GitHub prints them",
                "python: [3.10, \"3.10\", 3.9, 1e3]",
                &["j (3.1)", "j (3.10)", "j (3.9)", "j (1000)"],
            ),
            ("booleans and nulls", "flag: [true, false, null]", &["j (true)", "j (false)", "j ()"]),
            (
                "objects are left out of the name",
                "cfg:\n          - {os: a}\n          - {os: b}\n        os: [x]",
                &["j (x)", "j (x)"],
            ),
        ];
        for (name, matrix, want) in tests {
            let src = format!(
                "on: push\njobs:\n  j:\n    runs-on: ubuntu-latest\n    strategy:\n      matrix:\n        {matrix}\n    steps:\n      - run: echo\n"
            );
            let p = plan_of(&src, &[]);
            assert_eq!(cell_names(p.job("j").unwrap()), *want, "{name}");
        }
    }

    /// `TestMatrixDynamic`.
    #[test]
    fn matrix_dynamic() {
        for (name, m) in [
            ("whole matrix", "matrix: ${{ fromJSON(needs.a.outputs.m) }}"),
            ("row", "matrix:\n        os: ${{ fromJSON(needs.a.outputs.os) }}"),
            ("include", "matrix:\n        include: ${{ fromJSON(needs.a.outputs.inc) }}"),
            ("strategy", "${{ fromJSON(needs.a.outputs.s) }}"),
        ] {
            let head = "on: push\njobs:\n  a:\n    runs-on: ubuntu-latest\n    steps:\n      - run: echo\n  j:\n    needs: a\n    runs-on: ubuntu-latest\n    strategy:";
            let src = if name == "strategy" {
                format!("{head} {m}\n    steps:\n      - run: echo\n")
            } else {
                format!("{head}\n      {m}\n    steps:\n      - run: echo\n")
            };
            let p = plan_of(&src, &[]);
            let pj = p.job("j").unwrap();
            assert!(
                !pj.dynamic.is_empty() && pj.cells.is_empty(),
                "{name}: dynamic = {:?}, cells = {}",
                pj.dynamic,
                pj.cells.len()
            );
        }
    }

    /// `TestPlanOrderAndSelection`.
    #[test]
    fn plan_order_and_selection() {
        let src = "on: push
jobs:
  deploy:
    needs: [test, lint]
    runs-on: ubuntu-latest
    steps: [{run: echo}]
  test:
    needs: build
    runs-on: ubuntu-latest
    steps: [{run: echo}]
  build:
    runs-on: ubuntu-latest
    steps: [{run: echo}]
  lint:
    runs-on: ubuntu-latest
    steps: [{run: echo}]
";
        let p = plan_of(src, &[]);
        let order: Vec<&str> = p.jobs.iter().map(|j| j.id.as_str()).collect();
        assert_eq!(order.join(","), "build,lint,test,deploy");
        assert_eq!(
            (p.job("DEPLOY").unwrap().stage, p.job("build").unwrap().stage, p.job("test").unwrap().stage),
            (3, 1, 2)
        );
        let p = plan_of(src, &["test"]);
        for (id, want) in [("build", true), ("test", true), ("lint", false), ("deploy", false)] {
            assert_eq!(p.job(id).unwrap().selected, want, "{id} selected");
        }
        let err = build_plan(parse(src), "x", &["nope".to_string()], None).unwrap_err();
        assert!(err.contains("no job \"nope\""), "unknown job error = {err}");
    }

    /// `TestPlanCycleAndMissingNeed`.
    #[test]
    fn plan_cycle_and_missing_need() {
        let cyc = "on: push\njobs:\n  a:\n    needs: b\n    runs-on: x\n    steps: [{run: e}]\n  b:\n    needs: a\n    runs-on: x\n    steps: [{run: e}]\n";
        let err = build_plan(parse(cyc), "x", &[], None).unwrap_err();
        assert!(err.contains("cycle"), "cycle error = {err}");
        let miss = "on: push\njobs:\n  a:\n    needs: zzz\n    runs-on: x\n    steps: [{run: e}]\n";
        let err = build_plan(parse(miss), "x", &[], None).unwrap_err();
        assert!(err.contains("\"zzz\""), "missing need error = {err}");
    }
}
