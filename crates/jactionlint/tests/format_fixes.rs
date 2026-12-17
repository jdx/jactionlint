//! The fixes of findings in the SARIF and JSON outputs (`TestSARIFFixesMatchHkContract`,
//! `TestSARIFOmitsFixesWhichCannotBeApplied` and `TestFixInJSONOutput` of format_test.go), with a rule of the test
//! which reports every step with the fix it is given.

mod common;

use std::sync::{Arc, Mutex};

use jactionlint::{Error, Linter, LinterOptions, Output};
use jactionlint_config::Config;
use jactionlint_core::{Fix, TextEdit};
use jactionlint_rules::pass::{Pass, VisitResult};
use jactionlint_rules::rule::{Rule, RuleBase};
use jactionlint_workflow::ast::Step;
use serde_json::Value;

type FixFor = Arc<dyn Fn(&Step) -> Option<Fix> + Send + Sync>;

/// `fixRule`: reports each step, with the fix of `fixes`.
struct FixRule {
    base: RuleBase,
    fixes: FixFor,
}

impl Pass for FixRule {
    fn visit_step(&mut self, n: &Step) -> VisitResult {
        let fix = (self.fixes)(n);
        self.base.report_with_fix("fixable", n.pos, "this step has a fix", fix);
        Ok(())
    }
}

impl Rule for FixRule {
    fn base(&self) -> &RuleBase {
        &self.base
    }
    fn base_mut(&mut self) -> &mut RuleBase {
        &mut self.base
    }
}

/// `lintWithFixes`: wf.yaml linted in the format with [`FixRule`].
fn lint_with_fixes(src: &str, format: &str, fixes: FixFor) -> (String, Vec<Error>) {
    let (out, buf) = Output::buffer();
    let opts = LinterOptions {
        format: format.to_string(),
        config: Some(common::without_missing_timeout(Config::default())),
        on_rules_created: Some(Box::new(move |mut rules| {
            rules.push(Box::new(FixRule { base: RuleBase::new("fixer", ""), fixes: fixes.clone() }));
            rules
        })),
        ..Default::default()
    };
    let l = Linter::new(out, Output::discard(), opts).unwrap();
    let errs = l.lint("wf.yaml", src.as_bytes(), None).unwrap();
    (buf.text(), errs)
}

/// `sarifRunOf`.
fn sarif_run(out: &str) -> Value {
    let doc: Value = serde_json::from_str(out).unwrap_or_else(|e| panic!("not JSON: {e}\n{out}"));
    let runs = doc["runs"].as_array().unwrap_or_else(|| panic!("one run is expected: {out}"));
    assert_eq!(runs.len(), 1, "one run is expected: {out}");
    runs[0].clone()
}

/// `applySARIFFixes`: applies the first fix of every result as hk does, by lines and columns. It returns `None` when a
/// result has no fix, a region is outside the source or two replacements overlap.
fn apply_sarif_fixes(out: &str, src: &str) -> Option<String> {
    let run = sarif_run(out);
    let utf16_columns = run["columnKind"] != "unicodeCodePoints";
    let line_start = |n: i64| -> Option<(&str, usize)> {
        let mut off = 0;
        for (i, l) in src.split_inclusive('\n').enumerate() {
            if i as i64 + 1 == n {
                let text = l.strip_suffix('\n').unwrap_or(l);
                return Some((text.strip_suffix('\r').unwrap_or(text), off));
            }
            off += l.len();
        }
        None
    };
    let col_offset = |text: &str, col: i64| -> Option<usize> {
        let count = col - 1;
        let mut units = 0;
        for (off, r) in text.char_indices() {
            if units == count {
                return Some(off);
            }
            units += if utf16_columns { r.len_utf16() as i64 } else { 1 };
            if units > count {
                return None;
            }
        }
        (units == count).then_some(text.len())
    };
    let mut edits: Vec<(usize, usize, String)> = Vec::new();
    for r in run["results"].as_array().unwrap() {
        let fixes = r["fixes"].as_array().filter(|f| !f.is_empty())?;
        for change in fixes[0]["artifactChanges"].as_array().unwrap() {
            for rep in change["replacements"].as_array().unwrap() {
                let reg = &rep["deletedRegion"];
                let num = |k: &str, def: i64| reg[k].as_i64().unwrap_or(def);
                let (sl, sc) = (num("startLine", 0), num("startColumn", 1));
                let (el, ec) = (num("endLine", sl), num("endColumn", -1));
                let (st, so) = line_start(sl)?;
                let (et, eo) = line_start(el)?;
                let so2 = col_offset(st, sc)?;
                let eo2 = if ec < 0 { et.len() } else { col_offset(et, ec)? };
                edits.push((so + so2, eo + eo2, rep["insertedContent"]["text"].as_str().unwrap().to_string()));
            }
        }
    }
    for i in 0..edits.len() {
        for j in i + 1..edits.len() {
            let (mut a, mut b) = (&edits[i], &edits[j]);
            if a == b {
                continue;
            }
            if a.0 > b.0 {
                (a, b) = (b, a);
            }
            if b.0 < a.1 || (b.0 == a.0 && a.1 == a.0) {
                return None;
            }
        }
    }
    // Apply from the end
    edits.sort_by_key(|e| std::cmp::Reverse(e.0));
    let mut res = src.to_string();
    for (s, e, t) in edits {
        res.replace_range(s..e, &t);
    }
    Some(res)
}

/// `applyFixDirectly`: the edits of the fixes applied from the end.
fn apply_fix_directly(src: &str, fixes: &[Fix]) -> String {
    let mut edits: Vec<&TextEdit> = fixes.iter().flat_map(|f| &f.edits).collect();
    edits.sort_by_key(|e| std::cmp::Reverse(e.start));
    let mut res = src.as_bytes().to_vec();
    for e in edits {
        res.splice(e.start..e.end, e.new_text.bytes());
    }
    String::from_utf8(res).unwrap()
}

/// `fixSrcLF`.
const FIX_SRC_LF: &str = "on: push\njobs:\n  j:\n    runs-on: ubuntu-latest\n    steps:\n      - run: echo \"こんにちは😀\" # one\n      - run: echo two\n      - run: echo three\n";

fn edit(start: usize, end: usize, t: &str) -> TextEdit {
    TextEdit { start, end, new_text: t.to_string() }
}

fn fix(description: &str, unsafe_: bool, edits: Vec<TextEdit>) -> Fix {
    Fix { description: description.to_string(), unsafe_, edits }
}

#[test]
fn sarif_fixes_match_hk_contract() {
    for src in [FIX_SRC_LF.to_string(), FIX_SRC_LF.replace('\n', "\r\n")] {
        let name = if src.contains('\r') { "CRLF" } else { "LF" };
        // Step 1: replace the multi-byte string. Step 2: insert a line. Step 3: delete a comment-free tail
        let off = |s: &str| src.find(s).unwrap_or_else(|| panic!("{s:?} not found"));
        let greeting = off("こんにちは😀");
        let one = off(" # one");
        let two = off("echo two");
        let three = off("three");
        let by_line = [
            fix(
                "Replace the greeting",
                false,
                vec![edit(greeting, greeting + "こんにちは😀".len(), "hello"), edit(one, one + " # one".len(), "")],
            ),
            fix("Insert text", false, vec![edit(two, two, "set -e; ")]),
            fix("Replace to the end of the file's line", false, vec![edit(three, three + 5, "3\n      # added")]),
        ];
        let given = Arc::new(Mutex::new(Vec::new()));
        let (g, fixes) = (given.clone(), by_line.clone());
        let (out, errs) = lint_with_fixes(
            &src,
            "sarif",
            Arc::new(move |s: &Step| {
                let f = fixes.get(s.pos.line.wrapping_sub(6)).cloned();
                g.lock().unwrap().push(f.clone());
                f
            }),
        );
        assert_eq!(errs.len(), 3, "{name}: want 3 errors: {errs:?}");
        let given: Vec<Fix> = given.lock().unwrap().iter().map(|f| f.clone().unwrap()).collect();

        let run = sarif_run(&out);
        for (i, r) in run["results"].as_array().unwrap().iter().enumerate() {
            let fx = r["fixes"].as_array().unwrap_or_else(|| panic!("{name}: result {i} must have one fix: {r}"));
            assert_eq!(fx.len(), 1, "{name}: result {i} must have one fix: {r}");
            let f = &fx[0];
            assert_eq!(f["description"]["text"], given[i].description.as_str(), "{name}: unexpected description");
            let changes = f["artifactChanges"].as_array().unwrap();
            assert!(
                changes.len() == 1 && changes[0]["artifactLocation"]["uri"] == "wf.yaml",
                "{name}: unexpected changes: {changes:?}"
            );
            for rep in changes[0]["replacements"].as_array().unwrap() {
                let reg = &rep["deletedRegion"];
                for k in ["startLine", "startColumn", "endLine", "endColumn"] {
                    assert!(reg[k].is_number(), "{name}: deletedRegion must have {k}: {reg}");
                }
                assert!(rep["insertedContent"]["text"].is_string(), "{name}: insertedContent.text is required: {rep}");
            }
        }

        let have = apply_sarif_fixes(&out, &src)
            .unwrap_or_else(|| panic!("{name}: hk would not be able to apply the fixes:\n{out}"));
        assert_eq!(
            have,
            apply_fix_directly(&src, &given),
            "{name}: applying the SARIF fixes differs from applying the edits"
        );
    }
}

#[test]
fn sarif_omits_fixes_which_cannot_be_applied() {
    let src = FIX_SRC_LF;
    let a = src.find("echo two").unwrap();
    let b = src.find("echo three").unwrap();
    let (out, _) = lint_with_fixes(
        src,
        "sarif",
        Arc::new(move |s: &Step| match s.pos.line {
            6 => Some(fix("unsafe", true, vec![edit(a, a, "x")])),
            7 => Some(fix("safe", false, vec![edit(a, a + 4, "ECHO")])),
            // Overlaps the fix of the previous result
            8 => Some(fix("conflict", false, vec![edit(a + 2, b, "")])),
            _ => None,
        }),
    );
    let run = sarif_run(&out);
    let results = run["results"].as_array().unwrap();
    let has: Vec<bool> = results.iter().map(|r| r.get("fixes").is_some()).collect();
    // An unsafe fix and a fix which conflicts with an accepted one are not in the log: the finding stays unfixable
    // so that the step's own fixer runs
    assert_eq!(has, [false, true, false]);
    // ... and each says why in its properties, without a fixes entry
    for (i, want) in ["unsafe-edit", "", "edit-conflict"].into_iter().enumerate() {
        let props = &results[i]["properties"];
        let code = props["noFixCode"].as_str().unwrap_or_default();
        let reason = props["noFixReason"].as_str().unwrap_or_default();
        assert!(
            code == want && (want.is_empty() || !reason.is_empty()),
            "result {i}: noFixCode {code:?}, noFixReason {reason:?}, want code {want:?} and a reason"
        );
    }

    for (name, f) in [
        ("out of range", fix("", false, vec![edit(0, src.len() + 1, "")])),
        ("reversed", fix("", false, vec![edit(5, 3, "")])),
        ("no edit", fix("", false, vec![])),
        ("overlapping", fix("", false, vec![edit(0, 5, ""), edit(3, 6, "")])),
    ] {
        let (out, _) = lint_with_fixes(src, "sarif", Arc::new(move |s: &Step| (s.pos.line == 6).then(|| f.clone())));
        assert!(!out.contains(r#""fixes""#), "{name}: an invalid fix must be left out: {out}");
        assert!(out.contains(r#""noFixCode": "invalid-edit""#), "{name}: an invalid fix must say why: {out}");
    }
}

#[test]
fn fix_in_json_output() {
    let (out, errs) = lint_with_fixes(
        FIX_SRC_LF,
        "json",
        Arc::new(|s: &Step| (s.pos.line == 7).then(|| fix("d", false, vec![edit(1, 2, "x")]))),
    );
    assert_eq!(errs.len(), 3, "{errs:?}");
    let have: Value = serde_json::from_str(&out).unwrap();
    assert_eq!(have[1]["fix"]["description"], "d", "unexpected fix: {}", have[1]);
    assert!(have[0].get("fix").is_none(), "fix must be omitted: {}", have[0]);
}
