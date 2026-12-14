//! The evaluator against v2: tests/data/eval_corpus.txt holds expressions and templates with what the evaluator of
//! v2 (internal/runner/eval) makes of them in a fixed context. `TestRustEvalCorpus` (rust_eval_test.go) writes it:
//!
//! ```text
//! JACTIONLINT_UPDATE_RUST_EVAL=1 go test -run TestRustEvalCorpus ./internal/runner/eval
//! ```

use std::sync::Arc;

use jactionlint_core::gofmt::go_quote;
use jactionlint_expr::eval::{Env, EvalError, Value, from_json, refs, string_contexts, to_json, to_string, truthy};

/// `rustEvalResult` of the Go test.
fn render(r: Result<Value, EvalError>) -> String {
    match r {
        Ok(v) => format!("{} {} {}", go_quote(&to_json(&v)), go_quote(&to_string(&v)), truthy(&v)),
        Err(e) => format!("error {}", go_quote(&e.to_string())),
    }
}

struct Reader<'a> {
    text: &'a str,
}

impl<'a> Reader<'a> {
    fn line(&mut self) -> Option<&'a str> {
        if self.text.is_empty() {
            return None;
        }
        let (line, rest) = self.text.split_once('\n').unwrap_or((self.text, ""));
        self.text = rest;
        Some(line)
    }

    /// `n` bytes and the newline after them.
    fn bytes(&mut self, n: usize) -> &'a str {
        let s = &self.text[..n];
        self.text = &self.text[n + 1..];
        s
    }
}

#[test]
fn eval_matches_v2() {
    let text = std::fs::read_to_string(concat!(env!("CARGO_MANIFEST_DIR"), "/tests/data/eval_corpus.txt")).unwrap();
    let mut r = Reader { text: &text };
    let header = r.line().unwrap();
    let n: usize = header.strip_prefix("context ").unwrap().parse().unwrap();
    let Value::Object(ref contexts) = from_json(r.bytes(n)).unwrap() else { panic!("the context is not an object") };
    let env = Env {
        contexts: (**contexts).clone(),
        status: None,
        hash_files: Some(Arc::new(|p: &[String]| {
            if let Some(s) = p.iter().find(|s| *s == "missing") {
                return Err(format!("no file matches {}", go_quote(s)));
            }
            Ok(format!("h:{}", p.join(",")))
        })),
    };

    let (mut cases, mut checks, mut failures) = (0, 0, Vec::new());
    while let Some(header) = r.line() {
        let (kind, len) = header.strip_prefix("=== ").unwrap().split_once(' ').unwrap();
        let src = r.bytes(len.parse().unwrap());
        cases += 1;
        let mut got: Vec<String> = Vec::new();
        if kind == "expr" {
            got.push(format!("eval {}", render(env.eval(src))));
            got.push(format!("cond {}", render(env.condition(src).map(Value::Bool))));
        } else {
            got.push(format!("interpolate {}", render(env.interpolate(src).map(Value::String))));
            got.push(format!("value {}", render(env.value_of(src))));
            got.push(format!("cond {}", render(env.condition(src).map(Value::Bool))));
            got.push(match string_contexts(src) {
                Ok(names) => format!("contexts {}", go_quote(&names.join(","))),
                Err(e) => format!("contexts error {}", go_quote(&e.to_string())),
            });
            got.push(format!("refs {}", go_quote(&refs(src, "secrets").join(","))));
            got.push(format!("caneval {}", env.can_eval(src)));
        }
        for g in got {
            let want = r.line().unwrap();
            checks += 1;
            if g != want {
                failures.push(format!("{kind} {}:\n  want {want}\n  got  {g}", go_quote(src)));
            }
        }
    }
    eprintln!("{cases} cases, {checks} results, {} differ", failures.len());
    assert!(cases > 1000, "the corpus has only {cases} cases");
    assert!(failures.is_empty(), "{} of {checks} results differ from v2:\n{}", failures.len(), failures.join("\n"));
}
