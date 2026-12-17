//! The port of rule_ubuntu_slim_limits.go: what a job on the single-CPU runner ubuntu-slim cannot do.

use std::collections::BTreeMap;

use jactionlint_core::gofmt::{go_equal_fold, go_format_float, go_quote, go_to_lower};
use jactionlint_workflow::ast::{Exec, Job, Matrix, MatrixRow, RawYamlValue, Str, contains_expression};
use jactionlint_workflow::uses::SELF_REPOSITORY_USES_PREFIX;

use crate::pass::{Pass, VisitResult};
use crate::rule::{ActionScope, Rule, RuleBase, RuleFactory};
use crate::support::exprs::template_exprs;
use crate::support::matrix::overwritten_include_values;
use crate::support::posture::flatten_steps;
use crate::support::refs::chain_of;

/// `ubuntuSlimMaxTimeoutMinutes`: the job timeout of the single-CPU runner: "The job timeout for single-CPU runners is
/// 15 minutes. If a job reaches this limit, the job is terminated and fails."
/// https://docs.github.com/en/actions/reference/runners/github-hosted-runners#single-cpu-runners
pub(crate) const UBUNTU_SLIM_MAX_TIMEOUT_MINUTES: i64 = 15;

/// `RuleUbuntuSlimLimits`: reports what a job on ubuntu-slim cannot do. The runner runs the job inside an
/// unprivileged container instead of a VM, which has no Docker daemon, and ends a job after 15 minutes. A job
/// container, services and a Docker container action always fail; a timeout above 15 minutes is reported with the
/// option pedantic only.
pub struct RuleUbuntuSlimLimits {
    base: RuleBase,
    // TODO(LocalActionsCache): v2 also follows the local actions of the steps (`dockerActionIn`), which needs the
    // cache of action metadata that the actions family ports into `RuleEnv`. Until then a local action is not
    // looked into, as in v2 without a cache.
}

impl Default for RuleUbuntuSlimLimits {
    fn default() -> RuleUbuntuSlimLimits {
        RuleUbuntuSlimLimits::new()
    }
}

impl RuleUbuntuSlimLimits {
    pub fn new() -> RuleUbuntuSlimLimits {
        RuleUbuntuSlimLimits {
            base: RuleBase::new(
                "ubuntu-slim-limits",
                "Checks for jobs on ubuntu-slim runners that use what the single-CPU runner does not support",
            ),
        }
    }

    /// `dockerActionIn`: what a local action runs that needs a Docker daemon, or "".
    fn docker_action_in(&self, _spec: &str) -> String {
        String::new() // TODO(LocalActionsCache): needs the metadata of local actions
    }
}

/// The value of a matrix which is a string without an expression.
fn plain(v: &RawYamlValue) -> Option<&str> {
    match v {
        RawYamlValue::String { value, .. } if !contains_expression(value) => Some(value),
        _ => None,
    }
}

/// `ubuntuSlimMatrixValues`: every value that `${{ matrix.<key> }}` can take, or `None` when the matrix is not fully
/// known (an expression somewhere in it, or a key that no row or include defines). Unlike `matrix_labels` it never
/// drops a value that it cannot read, because the caller concludes something from all of them.
fn ubuntu_slim_matrix_values(label: &Str, m: Option<&Matrix>) -> Option<Vec<String>> {
    let m = m?;
    if m.expression.is_some() || !label.is_expression_assigned() {
        return None;
    }
    let (exprs, ok) = template_exprs(label);
    if !ok || exprs.len() != 1 {
        return None;
    }
    let (chain, _, ok) = chain_of(&exprs[0]);
    if !ok || chain.len() != 2 || chain[0] != "matrix" {
        return None;
    }
    let prop = &chain[1];
    let mut ret = ubuntu_slim_row_values(m, prop)?;
    if let Some(inc) = &m.include {
        if inc.expression.is_some() {
            return None;
        }
        // A value which later entries replace in every job it is added to is no label
        let replaced = overwritten_include_values(m, prop);
        for (i, c) in inc.combinations.iter().enumerate() {
            if c.expression.is_some() {
                return None;
            }
            for (key, a) in c.assigns.iter().flatten() {
                if go_equal_fold(key, prop) && !replaced.contains(&i) {
                    ret.push(plain(&a.value)?.to_string());
                }
            }
        }
    }
    (!ret.is_empty()).then_some(ret)
}

/// `maxMatrixCombinations`: bounds the product of the rows that is built to apply "exclude".
const MAX_MATRIX_COMBINATIONS: usize = 4096;

/// `ubuntuSlimRowValues`: the values of the row `prop` that some combination of the rows still runs. GitHub removes
/// the combinations that "exclude" lists before it adds the "include" ones. An exclusion is applied only when it is
/// fully known: every row has plain strings, and the entry of "exclude" has plain strings too. Anything else removes
/// nothing, so the result then has more values, never fewer. `None` when a value of the row cannot be read.
fn ubuntu_slim_row_values(m: &Matrix, prop: &str) -> Option<Vec<String>> {
    let rows = m.rows.as_ref();
    let Some(target) =
        rows.into_iter().flatten().filter(|(name, _)| go_equal_fold(name, prop)).map(|(_, r)| r).next_back()
    else {
        return Some(Vec::new());
    };
    let all = |target: &MatrixRow| -> Option<Vec<String>> {
        if target.expression.is_some() {
            return None;
        }
        target.values.iter().map(|v| plain(v).map(str::to_string)).collect()
    };

    // The exclusions which are known
    let mut excludes: Vec<BTreeMap<String, String>> = Vec::new();
    if let Some(ex) = &m.exclude
        && ex.expression.is_none()
    {
        for c in &ex.combinations {
            if c.expression.is_some() {
                continue;
            }
            let assigns = c.assigns.as_ref();
            let mut e = BTreeMap::new();
            let mut known = assigns.is_some_and(|a| !a.is_empty());
            for (key, a) in assigns.into_iter().flatten() {
                let Some(v) = plain(&a.value) else {
                    known = false;
                    break;
                };
                e.insert(go_to_lower(key), v.to_string());
            }
            if known {
                excludes.push(e);
            }
        }
    }
    if excludes.is_empty() {
        return all(target);
    }

    // The product of the rows, which must be all known to tell which combinations are left
    let mut names: Vec<String> = Vec::new();
    let mut values: BTreeMap<String, Vec<String>> = BTreeMap::new();
    let mut size: usize = 1;
    for (name, row) in rows.into_iter().flatten() {
        if row.expression.is_some() {
            return all(target);
        }
        let Some(vs) = row.values.iter().map(|v| plain(v).map(str::to_string)).collect::<Option<Vec<_>>>() else {
            return all(target);
        };
        let key = go_to_lower(name);
        size = size.saturating_mul(vs.len().max(1));
        names.push(key.clone());
        values.insert(key, vs);
        if size > MAX_MATRIX_COMBINATIONS {
            return all(target);
        }
    }
    names.sort();
    all(target)?;
    let prop = go_to_lower(prop);
    let mut ret = Vec::new();
    let mut combo: BTreeMap<String, String> = BTreeMap::new();
    walk(0, &names, &values, &excludes, &prop, &mut combo, &mut ret);
    Some(ret)
}

/// The `walk` of `ubuntuSlimRowValues`: the combinations of the rows from the i-th one on.
fn walk(
    i: usize,
    names: &[String],
    values: &BTreeMap<String, Vec<String>>,
    excludes: &[BTreeMap<String, String>],
    prop: &str,
    combo: &mut BTreeMap<String, String>,
    ret: &mut Vec<String>,
) {
    if i == names.len() {
        if excludes.iter().any(|e| e.iter().all(|(k, v)| combo.get(k) == Some(v))) {
            return;
        }
        // A missing value is "" in Go
        ret.push(combo.get(prop).cloned().unwrap_or_default());
        return;
    }
    for v in &values[&names[i]] {
        combo.insert(names[i].clone(), v.clone());
        walk(i + 1, names, values, excludes, prop, combo, ret);
    }
    combo.remove(&names[i]);
}

/// `runsOnlyOnUbuntuSlim`: whether every runner that the job can get is ubuntu-slim: its labels, and the values of
/// the matrix that they select, are all known and all "ubuntu-slim". A job that may also run elsewhere, or whose
/// runner is not known, is not one.
pub(crate) fn runs_only_on_ubuntu_slim(n: &Job) -> bool {
    let Some(r) = &n.runs_on else { return false };
    if r.group.is_some() {
        return false;
    }
    let m = n.strategy.as_ref().and_then(|s| s.matrix.as_ref());
    let labels: Vec<&Str> = r.labels_expr.iter().chain(r.labels.iter().flatten()).collect();
    if labels.is_empty() {
        return false;
    }
    for l in labels {
        if l.contains_expression() {
            let Some(vs) = ubuntu_slim_matrix_values(l, m) else { return false };
            if !vs.iter().all(|v| go_equal_fold(v, "ubuntu-slim")) {
                return false;
            }
            continue;
        }
        if !go_equal_fold(&l.value, "ubuntu-slim") {
            return false;
        }
    }
    true
}

/// `isLocalUsesSpec`.
fn is_local_uses_spec(spec: &str) -> bool {
    spec.starts_with("./") || spec.starts_with(SELF_REPOSITORY_USES_PREFIX)
}

impl Pass for RuleUbuntuSlimLimits {
    fn visit_job_pre(&mut self, n: &Job) -> VisitResult {
        if n.workflow_call.is_some() || !runs_only_on_ubuntu_slim(n) {
            return Ok(());
        }

        // A timeout above 15 is a setting that never takes effect, but it only fails a job which runs longer than 15
        // minutes. Generated workflows set it on jobs that finish in seconds, so it is the pedantic tier of the audit
        if let Some(t) = &n.timeout_minutes
            && t.expression.is_none()
            && t.value > UBUNTU_SLIM_MAX_TIMEOUT_MINUTES as f64
            && self.base.pedantic("ubuntu-slim-limits")
        {
            self.base.report_id(
                "ubuntu-slim-limits",
                t.pos,
                format!(
                    "\"timeout-minutes\" is {}, but GitHub terminates a job on a single-CPU runner (ubuntu-slim) after {UBUNTU_SLIM_MAX_TIMEOUT_MINUTES} minutes, so the job fails at that time. set {UBUNTU_SLIM_MAX_TIMEOUT_MINUTES} or less, or use a runner with more CPUs for a job that takes longer",
                    go_format_float(t.value)
                ),
            );
        }

        const NO_DAEMON: &str = "ubuntu-slim runs the job inside an unprivileged container, which has no Docker daemon";
        if let Some(c) = &n.container {
            self.base.report_id(
                "ubuntu-slim-limits",
                c.pos,
                format!("\"container\" cannot be used on ubuntu-slim: {NO_DAEMON}, so the job container cannot start. use a runner with a VM such as ubuntu-latest"),
            );
        }
        if let Some(s) = &n.services
            && s.expression.is_none()
            && s.value.as_ref().is_some_and(|v| !v.is_empty())
        {
            self.base.report_id(
                "ubuntu-slim-limits",
                s.pos,
                format!("\"services\" cannot be used on ubuntu-slim: {NO_DAEMON}, so the service containers cannot start. use a runner with a VM such as ubuntu-latest"),
            );
        }
        for st in flatten_steps(n.steps.as_deref().unwrap_or_default()) {
            let Some(Exec::Action(a)) = &st.exec else { continue };
            let Some(uses) = &a.uses else { continue };
            let spec = &uses.value;
            if spec.starts_with("docker://") {
                self.base.report_id(
                    "ubuntu-slim-limits",
                    uses.pos,
                    format!(
                        "the Docker container action {} cannot run on ubuntu-slim: {NO_DAEMON}. use a runner with a VM such as ubuntu-latest",
                        go_quote(spec)
                    ),
                );
            } else if is_local_uses_spec(spec) {
                let why = self.docker_action_in(spec);
                if !why.is_empty() {
                    self.base.report_id(
                        "ubuntu-slim-limits",
                        uses.pos,
                        format!(
                            "the action {} runs {why}, which cannot run on ubuntu-slim: {NO_DAEMON}. use a runner with a VM such as ubuntu-latest",
                            go_quote(spec)
                        ),
                    );
                }
            }
        }
        Ok(())
    }
}

impl Rule for RuleUbuntuSlimLimits {
    fn base(&self) -> &RuleBase {
        &self.base
    }
    fn base_mut(&mut self) -> &mut RuleBase {
        &mut self.base
    }
}

/// The factory of the rule, which `rule::PORTED` lists.
pub static FACTORY: RuleFactory = RuleFactory {
    name: "ubuntu-slim-limits",
    ids: &["ubuntu-slim-limits"],
    action: ActionScope::NotApplicable,
    action_except: &[],
    new: |_env| vec![Box::new(RuleUbuntuSlimLimits::new())],
};

#[cfg(test)]
mod tests {
    use super::*;
    use crate::rules::runner_label::{lint_with, test_config};

    const PEDANTIC_SLIM: &str = "profile: default\nrules:\n  ubuntu-slim-limits:\n    pedantic: true\n";

    fn slim_job(extra: &str) -> String {
        format!("on: push\njobs:\n  j:\n    runs-on: ubuntu-slim\n{extra}    steps:\n      - run: echo\n")
    }

    fn slim(cfg: &str, src: &str) -> Vec<String> {
        lint_with(&[&FACTORY], test_config(cfg), None, src)
            .into_iter()
            .filter(|e| e.id == "ubuntu-slim-limits")
            .map(|e| e.message)
            .collect()
    }

    fn matrix_job(matrix: &str) -> String {
        format!(
            "on: push\njobs:\n  j:\n    runs-on: ${{{{ matrix.os }}}}\n    container: node:22\n    strategy:\n      matrix:{matrix}    steps:\n      - run: echo\n"
        )
    }

    #[test]
    fn ubuntu_slim_limits() {
        let cases: Vec<(&str, String, &[&str], &str)> = vec![
            (
                "timeout above 15",
                slim_job("    timeout-minutes: 16\n"),
                &[r#""timeout-minutes" is 16, but GitHub terminates a job on a single-CPU runner (ubuntu-slim) after 15 minutes"#],
                PEDANTIC_SLIM,
            ),
            ("timeout above 15 is only pedantic", slim_job("    timeout-minutes: 16\n"), &[], ""),
            (
                "timeout above 15 with the option off",
                slim_job("    timeout-minutes: 16\n"),
                &[],
                "profile: pedantic\nrules:\n  ubuntu-slim-limits:\n    pedantic: false\n",
            ),
            ("fractional timeout above 15", slim_job("    timeout-minutes: 15.5\n"), &["is 15.5"], PEDANTIC_SLIM),
            ("timeout of exactly 15", slim_job("    timeout-minutes: 15\n"), &[], ""),
            (
                "timeout of a step is not the job",
                slim_job("") + "      - run: echo\n        timeout-minutes: 60\n",
                &[],
                "",
            ),
            ("no timeout", slim_job(""), &[], ""),
            ("timeout expression", slim_job("    timeout-minutes: ${{ fromJSON(vars.T) }}\n"), &[], ""),
            ("container", slim_job("    container: node:22\n"), &[r#""container" cannot be used on ubuntu-slim"#], ""),
            (
                "container with image",
                slim_job("    container:\n      image: node:22\n"),
                &[r#""container" cannot be used on ubuntu-slim"#],
                "",
            ),
            (
                "services",
                slim_job("    services:\n      db:\n        image: postgres\n"),
                &[r#""services" cannot be used on ubuntu-slim"#],
                "",
            ),
            (
                "docker step",
                "on: push\njobs:\n  j:\n    runs-on: ubuntu-slim\n    steps:\n      - uses: docker://alpine:3.22\n".into(),
                &[r#"Docker container action "docker://alpine:3.22" cannot run on ubuntu-slim"#],
                "",
            ),
            (
                "docker step in a parallel group",
                "on: push\njobs:\n  j:\n    runs-on: ubuntu-slim\n    steps:\n      - parallel:\n          - run: echo\n          - uses: docker://alpine:3.22\n".into(),
                &[r#""docker://alpine:3.22" cannot run on ubuntu-slim"#],
                "",
            ),
            (
                "docker step in a nested parallel group",
                "on: push\njobs:\n  j:\n    runs-on: ubuntu-slim\n    steps:\n      - parallel:\n          - parallel:\n              - uses: docker://alpine:3.22\n".into(),
                &["docker://alpine:3.22"],
                "",
            ),
            (
                "run docker commands is not reported",
                "on: push\njobs:\n  j:\n    runs-on: ubuntu-slim\n    steps:\n      - run: docker build .\n".into(),
                &[],
                "",
            ),
            (
                "upper case label",
                "on: push\njobs:\n  j:\n    runs-on: Ubuntu-Slim\n    container: node:22\n    steps:\n      - run: echo\n".into(),
                &["container"],
                "",
            ),
            (
                "list of one label",
                "on: push\njobs:\n  j:\n    runs-on: [ubuntu-slim]\n    timeout-minutes: 20\n    steps:\n      - run: echo\n".into(),
                &["20"],
                PEDANTIC_SLIM,
            ),
            ("matrix of ubuntu-slim only", matrix_job("\n        os: [ubuntu-slim]\n"), &["container"], ""),
            (
                "matrix include of a value which a later entry replaces",
                matrix_job("\n        n: [1]\n        include:\n          - os: ubuntu-latest\n          - os: ubuntu-slim\n"),
                &["container"],
                "",
            ),
            (
                "matrix include of ubuntu-slim only",
                matrix_job("\n        include:\n          - os: ubuntu-slim\n          - os: ubuntu-slim\n            x: 1\n"),
                &["container"],
                "",
            ),
            (
                "another runner",
                "on: push\njobs:\n  j:\n    runs-on: ubuntu-latest\n    timeout-minutes: 60\n    container: node:22\n    steps:\n      - run: echo\n".into(),
                &[],
                "",
            ),
            (
                "two labels",
                "on: push\njobs:\n  j:\n    runs-on: [ubuntu-slim, ubuntu-latest]\n    container: node:22\n    steps:\n      - run: echo\n".into(),
                &[],
                "",
            ),
            (
                "self-hosted with the label",
                "on: push\njobs:\n  j:\n    runs-on: [self-hosted, ubuntu-slim]\n    container: node:22\n    steps:\n      - run: echo\n".into(),
                &[],
                "",
            ),
            (
                "runner group",
                "on: push\njobs:\n  j:\n    runs-on:\n      group: slim\n    container: node:22\n    steps:\n      - run: echo\n".into(),
                &[],
                "",
            ),
            ("matrix with another runner", matrix_job("\n        os: [ubuntu-slim, ubuntu-latest]\n"), &[], ""),
            (
                "exclude removes the other runner",
                matrix_job("\n        os: [ubuntu-slim, ubuntu-latest]\n        exclude:\n          - os: ubuntu-latest\n"),
                &["container"],
                "",
            ),
            (
                "exclude of a combination of two rows removes the other runner",
                matrix_job("\n        os: [ubuntu-slim, windows-latest]\n        v: [1, 2]\n        exclude:\n          - os: windows-latest\n            v: 1\n          - os: windows-latest\n            v: 2\n"),
                &["container"],
                "",
            ),
            (
                "exclude of a part of the combinations leaves the other runner",
                matrix_job("\n        os: [ubuntu-slim, windows-latest]\n        v: [1, 2]\n        exclude:\n          - os: windows-latest\n            v: 1\n"),
                &[],
                "",
            ),
            (
                "exclude which is an expression removes nothing",
                matrix_job("\n        os: [ubuntu-slim, ubuntu-latest]\n        exclude:\n          - os: ${{ vars.X }}\n"),
                &[],
                "",
            ),
            (
                "exclude list which is an expression removes nothing",
                matrix_job("\n        os: [ubuntu-slim, ubuntu-latest]\n        exclude: ${{ fromJSON(vars.X) }}\n"),
                &[],
                "",
            ),
            (
                "exclude of another key removes nothing",
                matrix_job("\n        os: [ubuntu-slim, ubuntu-latest]\n        exclude:\n          - os: ubuntu-latest\n            node: 20\n"),
                &[],
                "",
            ),
            (
                "include after the exclude adds a runner back",
                matrix_job("\n        os: [ubuntu-slim, ubuntu-latest]\n        exclude:\n          - os: ubuntu-latest\n        include:\n          - os: ubuntu-latest\n"),
                &[],
                "",
            ),
            (
                "exclude removes every combination",
                matrix_job("\n        os: [ubuntu-slim]\n        exclude:\n          - os: ubuntu-slim\n"),
                &[],
                "",
            ),
            (
                "matrix include with another runner",
                matrix_job("\n        os: [ubuntu-slim]\n        include:\n          - os: macos-latest\n"),
                &[],
                "",
            ),
            (
                "matrix value which is an expression",
                matrix_job("\n        os: [ubuntu-slim, '${{ vars.OS }}']\n"),
                &[],
                "",
            ),
            ("matrix from JSON", matrix_job(" ${{ fromJSON(vars.M) }}\n"), &[], ""),
            ("matrix row from JSON", matrix_job("\n        os: ${{ fromJSON(vars.OS) }}\n"), &[], ""),
            ("undefined matrix key", matrix_job("\n        x: [1]\n"), &[], ""),
            (
                "expression of vars",
                "on: push\njobs:\n  j:\n    runs-on: ${{ vars.RUNNER }}\n    container: node:22\n    steps:\n      - run: echo\n".into(),
                &[],
                "",
            ),
            ("a reusable workflow call", "on: push\njobs:\n  j:\n    uses: ./.github/workflows/x.yaml\n".into(), &[], ""),
        ];
        for (what, src, want, cfg) in cases {
            let cfg = if cfg.is_empty() { "profile: default\n" } else { cfg };
            let got = slim(cfg, &src);
            assert_eq!(got.len(), want.len(), "{what}: {got:?}");
            for (g, w) in got.iter().zip(want) {
                assert!(g.contains(w), "{what}: {w:?} is not in {g:?}");
            }
        }
    }

    #[test]
    fn ubuntu_slim_limits_profile() {
        let src = slim_job("    container: node:22\n");
        assert!(slim("profile: correctness\n", &src).is_empty());
        assert_eq!(slim("profile: default\n", &src).len(), 1);
        assert!(slim("profile: default\nrules:\n  ubuntu-slim-limits: off\n", &src).is_empty());
        let long = slim_job("    timeout-minutes: 60\n");
        assert!(slim("profile: default\n", &long).is_empty());
        assert_eq!(slim("profile: pedantic\n", &long).len(), 1);
    }
}
