//! The tests of expr_scan_test.go and expr_cache_test.go.

use super::*;
use jactionlint_workflow::ast::Exec;

/// `TestScanExprsPositions`.
#[test]
fn scan_exprs_positions() {
    for (name, step) in [
        ("plain", "      - run: echo ${{ github.head_ref }}\n"),
        ("double quoted", "      - run: \"echo ${{ github.head_ref }}\"\n"),
        ("single quoted", "      - run: 'echo ${{ github.head_ref }}'\n"),
        ("literal block", "      - run: |\n          echo a\n          echo ${{ github.head_ref }}\n"),
        (
            "literal block with blank lines",
            "      - run: |\n\n          echo a\n\n          echo ${{ github.head_ref }}\n",
        ),
        ("folded block", "      - run: >\n          echo a\n          echo ${{ github.head_ref }}\n"),
        ("folded block strip", "      - run: >-\n          echo a\n          echo ${{ github.head_ref }} b\n"),
        ("plain multi-line", "      - run: echo a\n          echo ${{ github.head_ref }}\n"),
        (
            "plain multi-line with a placeholder on the first line",
            "      - run: echo ${{ github.sha }}\n          echo ${{ github.head_ref }}\n",
        ),
        (
            "expression across lines of a folded block",
            "      - run: >-\n          echo ${{\n            github.head_ref }}\n",
        ),
        ("multi-byte characters", "      - run: echo \u{3042}\u{3044} ${{ github.head_ref }}\n"),
        (
            "multi-byte characters in a literal block",
            "      - run: |\n          echo \u{3042}\u{3044} ${{ github.head_ref }}\n",
        ),
    ] {
        let src = format!("on: push\njobs:\n  j:\n    runs-on: ubuntu-latest\n    steps:\n{step}");
        let (w, errs) = jactionlint_workflow::parse(&src);
        assert!(errs.is_empty(), "{name}: {errs:?}");
        let w = w.unwrap();
        let job = w.jobs.as_ref().unwrap().values().next().unwrap();
        let Some(Exec::Run(r)) = &job.steps.as_ref().unwrap()[0].exec else { panic!("{name}") };
        let run = r.run.as_ref().unwrap();
        let idx = SourceIndex::new(src.as_bytes());
        let spans = scan_exprs(run);
        let found = spans.iter().rfind(|s| s.src.contains("head_ref")).unwrap_or_else(|| panic!("{name}"));
        let want = idx.line_col(src.rfind("github.head_ref").unwrap());
        let got = found.tok_pos(Some(&idx), run, found.node.token());
        assert_eq!((got.line, got.col), want, "{name}: position of the token");
        let text = found.text(run);
        if !text.contains('\n') {
            let off = idx.value_offset(run, found.start);
            assert!(off.is_some_and(|o| idx.matches(o, text)), "{name}: offset of the placeholder {off:?} ({text:?})");
        }
    }
}

/// `freshWholeExpr`: [`parse_whole_expr`] as Go writes it without the shared parse.
fn fresh_whole_expr(value: &str) -> Option<(ExprNode, String, usize)> {
    let trimmed = value.trim_matches(go_space);
    let lead = value.len() - value.trim_start_matches([' ', '\t', '\r', '\n']).len();
    if let Some(rest) = trimmed.strip_prefix("${{") {
        if !jactionlint_workflow::ast::is_expr_assigned(value) {
            return None;
        }
        let inner = rest.strip_suffix("}}").unwrap_or(rest);
        return parse_src(inner).ok().map(|n| (n, inner.to_string(), lead + 3));
    }
    if value.contains("${{") {
        return None;
    }
    parse_src(trimmed).ok().map(|n| (n, trimmed.to_string(), lead))
}

/// `TestParseWholeExprMatchesAFreshParse`, and the syntax tree is the one of the placeholder when the value is one.
#[test]
fn parse_whole_expr_matches_a_fresh_parse() {
    for v in [
        "${{ github.actor == 'x' }}",
        "  ${{ github.actor == 'x' }}  ",
        "${{github.actor}}",
        "${{ '}}' }}",
        "${{ a }} ${{ b }}",
        "${{ a }} junk",
        "${{ ( }}",
        "",
        "github.actor",
        "  github.actor ",
        "!cancelled() ",
        "\n  true",
        "a }} b",
        "${{ a ",
        "true\u{a0}",
        "\u{a0}false",
        "\u{2003}true\u{2003}",
        "${{ a }}\u{a0}",
        "\u{a0}${{ a }}\u{a0}",
        "${{ a\u{a0}}}",
        "${{ a }} && ${{ b }}",
        "${{ a }} && b",
        "${{ a }}x",
        "${{ a }} }}",
        "${{ a }}\n${{ b }}",
    ] {
        let s = Str { value: v.to_string(), ..Default::default() };
        let have = parse_whole_expr(&s);
        assert_eq!(have, fresh_whole_expr(v), "{v:?}");
        let ps = placeholders(&s);
        if let Some((node, _, _)) = &have
            && !ps.failed
            && ps.list.len() == 1
            && v.trim_matches(go_space) == &v[ps.list[0].after - 3..ps.list[0].after + ps.list[0].n]
        {
            assert_eq!(node, &ps.list[0].node, "{v:?}");
        }
    }
}

#[test]
fn literals() {
    let s = |v: &str| Str { value: v.to_string(), ..Default::default() };
    assert_eq!(literal_string(Some(&s("max"))), Some("max".to_string()));
    assert_eq!(literal_string(Some(&s("${{ 'max' }}"))), Some("max".to_string()));
    assert_eq!(literal_string(Some(&s("${{ true }}"))), None);
    assert_eq!(literal_string(Some(&s("${{ env.X }}"))), None);
    assert_eq!(literal_string(None), None);
    let b = |v: bool, e: Option<&str>| Bool { value: v, expression: e.map(s), ..Default::default() };
    assert!(literal_true(Some(&b(true, None))));
    assert!(!literal_true(Some(&b(false, None))));
    assert!(literal_true(Some(&b(false, Some("${{ true }}")))));
    assert!(!literal_true(Some(&b(false, Some("${{ false }}")))));
    assert!(!literal_true(Some(&b(false, Some("${{ env.X }}")))));
    assert!(!literal_true(None));
    let (nodes, ok) = template_exprs(&s("${{ a }} ${{ ( }} ${{ b }}"));
    assert_eq!((nodes.len(), ok), (1, false));
    assert!(cond_expr(&s("a && b")).is_ok());
}
