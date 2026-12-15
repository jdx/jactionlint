//! Helpers of the unit tests of the rules: lint a workflow with the rules of one factory.

use std::sync::Arc;

use jactionlint_core::Error;

use crate::pass::Visitor;
use crate::rule::{RuleEnv, RuleFactory};

/// The findings of the rules of the factory for the workflow, with the configuration (YAML) if any.
pub fn lint(factory: &RuleFactory, src: &str, cfg: Option<&str>) -> Vec<Error> {
    let (_, errs) = jactionlint_workflow::parse(src);
    assert!(errs.is_empty(), "{errs:?}");
    lint_with_syntax_errors(factory, src, cfg)
}

/// [`lint`] of a workflow which may have syntax errors, as the linter runs the rules on what the parser could read.
pub fn lint_with_syntax_errors(factory: &RuleFactory, src: &str, cfg: Option<&str>) -> Vec<Error> {
    let (w, _) = jactionlint_workflow::parse(src);
    let w = w.expect("the workflow has a syntax tree");
    let cfg = cfg.map(|c| Arc::new(jactionlint_config::parse_config(c.as_bytes()).unwrap()));
    let mut env = RuleEnv::new("ci.yaml", src.as_bytes(), ".");
    env.config = cfg.clone();
    let mut rules = (factory.new)(&mut env);
    for r in &mut rules {
        if let Some(c) = &cfg {
            r.base_mut().set_config(c.clone());
        }
    }
    let mut v = Visitor::new();
    for r in &mut rules {
        v.add_pass(r.as_mut());
    }
    v.visit(&w).unwrap();
    drop(v);
    let mut out = Vec::new();
    for r in &mut rules {
        out.extend(r.base_mut().take_errs());
    }
    out
}

/// The lines of the findings with the ID.
pub fn lines(errs: &[Error], id: &str) -> Vec<usize> {
    errs.iter().filter(|e| e.id == id).map(|e| e.line).collect()
}
