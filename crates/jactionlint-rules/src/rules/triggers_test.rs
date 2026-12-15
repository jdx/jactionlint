//! What the unit tests of the rules of the triggers family share: `lintFileWithConfig` of v2 for the rules alone.

use std::sync::Arc;

use jactionlint_config::{Config, parse_config};
use jactionlint_core::Error;

use crate::pass::Visitor;
use crate::rule::{RuleEnv, RuleFactory};

/// The configuration of `ruleConfig` of v2: the rules on at the level error, and the default of everything else.
pub(crate) fn rule_config(ids: &[&str]) -> Config {
    // v2 runs the tests of the rules with the profile correctness (`implicitProfile`)
    let mut y = String::from("profile: correctness\nrules:\n");
    for id in ids {
        y.push_str(&format!("  {id}: error\n"));
    }
    parse_config(y.as_bytes()).unwrap()
}

/// `mustParseConfig`.
pub(crate) fn config(src: &str) -> Config {
    parse_config(src.as_bytes()).unwrap()
}

/// Lints the workflow with the rules of the factories and the configuration, and returns the findings in the order
/// of their positions, as the linter sorts them. The findings of the parser are left out unless the file is not
/// valid YAML.
pub(crate) fn lint(factories: &[&RuleFactory], cfg: Option<Config>, src: &str) -> Vec<Error> {
    // A file which is not valid YAML gives only the error of the parser, as in v2
    let (Some(w), _) = jactionlint_workflow::parse(src) else { return jactionlint_workflow::parse(src).1 };
    let cfg = cfg.map(Arc::new);
    let mut env = RuleEnv::new("ci.yaml", src.as_bytes(), ".");
    env.config = cfg.clone();
    let mut rules = Vec::new();
    for f in factories {
        rules.extend((f.new)(&mut env));
    }
    for r in rules.iter_mut() {
        if let Some(c) = &cfg {
            r.base_mut().set_config(c.clone());
        }
    }
    {
        let mut v = Visitor::new();
        for r in rules.iter_mut() {
            v.add_pass(r.as_mut());
        }
        v.visit(&w).unwrap();
    }
    let mut out: Vec<Error> = rules.iter_mut().flat_map(|r| r.base_mut().take_errs()).collect();
    out.sort_by_key(|e| (e.line, e.column));
    out
}

/// `errsWithID`.
pub(crate) fn with_id(errs: Vec<Error>, id: &str) -> Vec<Error> {
    errs.into_iter().filter(|e| e.id == id).collect()
}

/// The lines of the findings with the ID (`wantLines`).
pub(crate) fn lines(errs: &[Error], id: &str) -> Vec<usize> {
    errs.iter().filter(|e| e.id == id).map(|e| e.line).collect()
}

/// Applies the edits of the fixes of the findings to the source.
pub(crate) fn apply(src: &str, errs: &[Error]) -> String {
    let mut edits: Vec<_> = errs.iter().filter_map(|e| e.fix.as_ref()).flat_map(|f| f.edits.iter()).collect();
    edits.sort_by_key(|e| std::cmp::Reverse(e.start));
    let mut s = src.to_string();
    for e in edits {
        s.replace_range(e.start..e.end, &e.new_text);
    }
    s
}
