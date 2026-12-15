//! The test helpers of the family, and the tests of script_taint.go (script_taint_test.go,
//! script_taint_users_test.go).

use std::sync::Arc;

use jactionlint_core::Error;

use crate::pass::Visitor;
use crate::rule::{RuleEnv, RuleFactory};

/// Lints the source with the rules of the factories, as `lintBatchD` does with the configuration given as YAML
/// (`rules: ...`), and returns the findings sorted by position. A path that ends with action.yml or action.yaml is
/// read as the metadata of an action.
pub(crate) fn lint_path(path: &str, factories: &[&RuleFactory], src: &str, config: &str) -> Vec<Error> {
    let action = path.ends_with("action.yml") || path.ends_with("action.yaml");
    let (w, errs) =
        if action { jactionlint_workflow::action::parse_action(src) } else { jactionlint_workflow::parse(src) };
    assert!(errs.is_empty(), "{errs:?}\n{src}");
    let w = w.unwrap();
    let cfg = Arc::new(jactionlint_config::parse_config(config.as_bytes()).unwrap());
    let mut env = RuleEnv::new(path, src.as_bytes(), "/");
    env.action = action;
    env.config = Some(cfg.clone());
    let mut rules = Vec::new();
    for f in factories {
        if action && !f.runs_on_actions() {
            continue;
        }
        rules.extend((f.new)(&mut env));
    }
    for r in rules.iter_mut() {
        r.base_mut().set_config(cfg.clone());
    }
    let mut v = Visitor::new();
    for r in rules.iter_mut() {
        v.add_pass(r.as_mut());
    }
    v.visit(&w).unwrap();
    let mut out: Vec<Error> = rules.iter_mut().flat_map(|r| r.base_mut().take_errs()).collect();
    out.sort_by_key(|e| (e.line, e.column));
    out
}

/// [`lint_path`] of a workflow.
pub(crate) fn lint(factories: &[&RuleFactory], src: &str, config: &str) -> Vec<Error> {
    lint_path("test.yaml", factories, src, config)
}

/// The number of findings with the ID.
pub(crate) fn count(errs: &[Error], id: &str) -> usize {
    errs.iter().filter(|e| e.id == id).count()
}

/// The configuration of the tests of the family (`allBatchDRules`): the rules of the family at the level error.
pub(crate) const ALL_RULES: &str = "rules:\n  github-env: error\n  command-injection: error\n  argument-injection: error\n  output-clobbering: error\n  unredacted-secrets: error\n  use-trusted-publishing: error\n";

/// The script indented as the block of `run: |` of the steps of the tests.
pub(crate) fn indent(script: &str) -> String {
    script.split('\n').map(|l| format!("          {l}\n")).collect()
}
