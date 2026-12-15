//! The port of rule_matrix.go: duplicate values of a matrix and `exclude` entries which match nothing.

use std::collections::HashSet;

use jactionlint_core::gofmt::{go_quote, sorted_quotes};
use jactionlint_workflow::ast::{Job, Matrix, MatrixRow, RawYamlValue, contains_expression};

use crate::pass::{Pass, VisitResult};
use crate::rule::{ActionScope, Rule, RuleBase, RuleFactory};

/// `RuleMatrix`: checks the `matrix:` of a job.
pub struct RuleMatrix {
    base: RuleBase,
}

impl RuleMatrix {
    pub fn new() -> RuleMatrix {
        RuleMatrix { base: RuleBase::new("matrix", "Checks for matrix combinations in \"matrix:\"") }
    }

    fn check_duplicate_in_row(&mut self, row: &MatrixRow) {
        if row.expression.is_some() {
            return; // Give up when ${{ }} is specified
        }
        let name = row.name.as_ref().map_or("", |n| n.value.as_str());
        let mut seen: Vec<&RawYamlValue> = Vec::with_capacity(row.values.len());
        for v in &row.values {
            if let Some(p) = seen.iter().find(|p| **p == v) {
                self.base.report_id(
                    "matrix-duplicate-value",
                    v.pos(),
                    format!(
                        "duplicate value {v} is found in matrix {}. the same value is at {}",
                        go_quote(name),
                        p.pos()
                    ),
                );
            } else {
                seen.push(v);
            }
        }
    }

    fn check_exclude(&mut self, m: &Matrix) {
        let Some(exclude) = m.exclude.as_ref().filter(|e| !e.combinations.is_empty()) else { return };

        // "include" combinations are processed after "exclude", so values only added by "include" can never be
        // excluded.
        // https://docs.github.com/en/actions/reference/workflows-and-actions/workflow-syntax#jobsjob_idstrategymatrixexclude
        let Some(all_rows) = m.rows.as_ref().filter(|r| !r.is_empty()) else {
            self.base.report_id(
                "matrix-invalid-exclude",
                m.pos,
                "\"exclude\" section exists but no matrix variation exists",
            );
            return;
        };

        let mut ignored = HashSet::new();
        let mut rows = Vec::new();
        for (n, r) in all_rows {
            if r.expression.is_some() {
                ignored.insert(n.as_str());
                continue;
            }
            rows.push((n.as_str(), &r.values));
        }

        for c in &exclude.combinations {
            'exclude: for (k, a) in c.assigns.iter().flatten() {
                if ignored.contains(k.as_str()) {
                    continue;
                }
                let Some((_, row)) = rows.iter().find(|(n, _)| *n == k) else {
                    let ss: Vec<&str> = rows.iter().map(|(n, _)| *n).collect();
                    self.base.report_id(
                        "matrix-invalid-exclude",
                        a.key.pos,
                        format!(
                            "{} in \"exclude\" section does not exist in matrix. available matrix configurations are {}",
                            go_quote(k),
                            sorted_quotes(&ss)
                        ),
                    );
                    continue;
                };

                for v in row.iter() {
                    if is_yaml_value_subset(v, &a.value) {
                        continue 'exclude;
                    }
                }

                // Note: do not use quotesBuilder
                let ss: Vec<String> = row.iter().map(|v| v.to_string()).collect();
                self.base.report_id(
                    "matrix-invalid-exclude",
                    a.value.pos(),
                    format!(
                        "value {} in \"exclude\" does not match in matrix {} combinations. possible values are {}",
                        a.value,
                        go_quote(k),
                        ss.join(", ")
                    ),
                );
            }
        }
    }
}

/// `isYAMLValueSubset`: whether the value of an `exclude` filter matches the value of the matrix.
fn is_yaml_value_subset(v: &RawYamlValue, sub: &RawYamlValue) -> bool {
    // When the filter side is dynamically constructed with some expression, it is not possible to statically check if
    // the filter matches the value. To avoid false positives, assume such filter always matches to the value. (#414)
    if let RawYamlValue::String { value, .. } = sub
        && contains_expression(value)
    {
        return true;
    }

    match v {
        // `exclude` filter can match to objects in matrix as subset of them (#249).
        RawYamlValue::Object { props, .. } => {
            let RawYamlValue::Object { props: sub, .. } = sub else { return false };
            sub.iter().all(|(n, s)| props.get(n).is_some_and(|p| is_yaml_value_subset(p, s)))
        }
        RawYamlValue::Array { elems, .. } => {
            let RawYamlValue::Array { elems: sub, .. } = sub else { return false };
            elems.len() == sub.len() && elems.iter().zip(sub).all(|(v, s)| is_yaml_value_subset(v, s))
        }
        // When some item is constructed with ${{ }} dynamically, give up checking combinations (#261)
        RawYamlValue::String { value, .. } => contains_expression(value) || v == sub,
    }
}

impl Default for RuleMatrix {
    fn default() -> RuleMatrix {
        RuleMatrix::new()
    }
}

impl Pass for RuleMatrix {
    fn visit_job_pre(&mut self, n: &Job) -> VisitResult {
        let Some(m) = n.strategy.as_ref().and_then(|s| s.matrix.as_ref()) else { return Ok(()) };
        if m.expression.is_some() {
            return Ok(());
        }
        for row in m.rows.iter().flat_map(|r| r.values()) {
            self.check_duplicate_in_row(row);
        }
        self.check_exclude(m);
        Ok(())
    }
}

impl Rule for RuleMatrix {
    fn base(&self) -> &RuleBase {
        &self.base
    }
    fn base_mut(&mut self) -> &mut RuleBase {
        &mut self.base
    }
}

/// The factory of the rule, which `rule::PORTED` lists.
pub static FACTORY: RuleFactory = RuleFactory {
    name: "matrix",
    ids: &["matrix-duplicate-value", "matrix-invalid-exclude"],
    action: ActionScope::NotApplicable,
    action_except: &[],
    new: |_env| vec![Box::new(RuleMatrix::new())],
};
