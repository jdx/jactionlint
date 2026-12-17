//! The tests of rule_batch_a_util_test.go.

use super::*;
use std::collections::HashSet;

use jactionlint_expr::visit_expr_node;

/// `richExprWorkflow`: an expression in every field which can hold one.
const RICH_EXPR_WORKFLOW: &str = r#"
name: ${{ secrets.M01 }}
run-name: ${{ secrets.M02 }}
on:
  workflow_call:
    outputs:
      out:
        value: ${{ secrets.M03 }}
env:
  A: ${{ secrets.M04 }}
defaults:
  run:
    shell: ${{ secrets.M05 }}
    working-directory: ${{ secrets.M06 }}
concurrency:
  group: ${{ secrets.M07 }}
  cancel-in-progress: ${{ secrets.M08 }}
jobs:
  build:
    name: ${{ secrets.M09 }}
    if: secrets.M10
    runs-on: ${{ secrets.M11 }}
    environment:
      name: ${{ secrets.M12 }}
      url: ${{ secrets.M13 }}
    concurrency:
      group: ${{ secrets.M14 }}
    outputs:
      o: ${{ secrets.M15 }}
    env:
      B: ${{ secrets.M16 }}
    defaults:
      run:
        shell: ${{ secrets.M17 }}
    timeout-minutes: ${{ secrets.M18 }}
    continue-on-error: ${{ secrets.M19 }}
    strategy:
      fail-fast: ${{ secrets.M20 }}
      max-parallel: ${{ secrets.M21 }}
      matrix:
        os: ["${{ secrets.M22 }}", plain]
        deep:
          - key: "${{ secrets.M23 }}"
          - [x, "${{ secrets.M24 }}"]
        include:
          - os: "${{ secrets.M25 }}"
            extra: "${{ secrets.M26 }}"
        exclude:
          - os: "${{ secrets.M27 }}"
    container:
      image: ${{ secrets.M28 }}
      credentials:
        username: ${{ secrets.M29 }}
        password: ${{ secrets.M30 }}
      env:
        C: ${{ secrets.M31 }}
      ports:
        - ${{ secrets.M32 }}
      volumes:
        - ${{ secrets.M33 }}
      options: ${{ secrets.M34 }}
    services:
      db:
        image: ${{ secrets.M35 }}
        command: ${{ secrets.M36 }}
        entrypoint: ${{ secrets.M37 }}
    steps:
      - name: ${{ secrets.M38 }}
        if: secrets.M39
        env:
          D: ${{ secrets.M40 }}
        continue-on-error: ${{ secrets.M41 }}
        timeout-minutes: ${{ secrets.M42 }}
        run: echo ${{ secrets.M43 }}
        shell: ${{ secrets.M44 }}
        working-directory: ${{ secrets.M45 }}
      - uses: ${{ secrets.M46 }}
        with:
          k: ${{ secrets.M47 }}
      - uses: docker://alpine
        with:
          entrypoint: ${{ secrets.M48 }}
          args: ${{ secrets.M49 }}
  matrix-expr:
    runs-on: ubuntu-latest
    strategy:
      matrix: ${{ secrets.M50 }}
    steps:
      - run: echo
  matrix-rows:
    runs-on: ubuntu-latest
    strategy:
      matrix:
        a: ${{ secrets.M51 }}
        include: ${{ secrets.M52 }}
        exclude:
          - ${{ secrets.M53 }}
    steps:
      - run: echo
  snap:
    runs-on: ubuntu-latest
    snapshot:
      image-name: ${{ secrets.M54 }}
      version: ${{ secrets.M55 }}
      if: secrets.M56
    steps:
      - run: echo
  call:
    uses: ./.github/workflows/x.yaml
    with:
      i: ${{ secrets.M57 }}
    secrets:
      s: ${{ secrets.M58 }}
"#;

fn parse(src: &str) -> Workflow {
    jactionlint_workflow::parse(src).0.expect("the fixture parses")
}

/// `TestWorkflowExprSitesVisitEveryExpression`.
#[test]
fn visits_every_expression() {
    let w = parse(RICH_EXPR_WORKFLOW);
    let marker = regex::Regex::new(r"M\d\d").unwrap();
    let want: std::collections::BTreeSet<String> =
        marker.find_iter(RICH_EXPR_WORKFLOW).map(|m| m.as_str().to_string()).collect();
    let mut got = HashSet::new();
    workflow_exprs(&w, &mut |_, o| {
        visit_expr_node(&o.root, |n, _, entering| {
            if let Some(name) = secret_name_of(n)
                && entering
            {
                got.insert(name.to_uppercase());
            }
        });
    });
    let missing: Vec<&String> = want.iter().filter(|m| !got.contains(*m)).collect();
    assert!(missing.is_empty(), "workflow_expr_sites does not visit {missing:?}");
}

/// `TestMatrixExprPositions`, with the positions of the occurrences instead of the findings of secrets-outside-env:
/// a secret in a matrix value is found whether the value is plain, quoted, a block scalar or an item of a flow
/// sequence.
#[test]
fn matrix_expr_positions() {
    let src = concat!(
        "on: push\n",
        "jobs:\n",
        "  a:\n",
        "    runs-on: ubuntu-latest\n",
        "    strategy:\n",
        "      matrix:\n",
        "        plain:\n",
        "          - ${{ secrets.PLAIN }}\n",
        "        double:\n",
        "          - \"${{ secrets.DOUBLE }}\"\n",
        "        single:\n",
        "          - '${{ secrets.SINGLE }}'\n",
        "        block:\n",
        "          - |\n",
        "            x ${{ secrets.BLOCK }}\n",
        "        flow: ['${{ secrets.FLOW }}', \"${{ secrets.FLOWQ }}\"]\n",
        "        include:\n",
        "          - k: ${{ secrets.INC }}\n",
        "            q: \"${{ secrets.INCQ }}\"\n",
        "        exclude:\n",
        "          - k: '${{ secrets.EXC }}'\n",
        "    steps:\n",
        "      - run: echo\n",
    );
    let lines: Vec<&str> = src.split('\n').collect();
    let w = parse(src);
    let mut got = std::collections::HashMap::new();
    workflow_exprs(&w, &mut |_, o| {
        visit_expr_node(&o.root, |n, _, entering| {
            if let Some(name) = secret_name_of(n)
                && entering
            {
                let p = o.pos_of(n);
                got.insert(name.to_uppercase(), (p.line, p.col));
            }
        });
    });
    for (name, line) in [
        ("PLAIN", 8),
        ("DOUBLE", 10),
        ("SINGLE", 12),
        ("BLOCK", 15),
        ("FLOW", 16),
        ("FLOWQ", 16),
        ("INC", 18),
        ("INCQ", 19),
        ("EXC", 21),
    ] {
        let want = (line, lines[line - 1].find(&format!("secrets.{name}")).unwrap() + 1);
        assert_eq!(got.get(name), Some(&want), "{name}");
    }
}

#[test]
fn a_string_of_two_fields_is_visited_once() {
    let w = parse(
        "on: push\njobs:\n  j:\n    runs-on: ubuntu-latest\n    container: ${{ secrets.C }}\n    steps:\n      - run: echo\n",
    );
    let mut n = 0;
    workflow_exprs(&w, &mut |_, _| n += 1);
    assert_eq!(n, 1);
}

#[test]
fn a_string_of_two_fields_is_visited_once_in_every_section() {
    for (section, n) in [
        ("container: ${{ secrets.C }}", 1),
        ("concurrency: ${{ secrets.C }}", 1),
        ("environment: ${{ secrets.C }}", 1),
        ("strategy: ${{ secrets.C }}", 1),
        // The expression of `defaults.run` is also its shell and its working directory
        ("defaults:\n      run: ${{ secrets.C }}", 1),
        // Two fields with the same text are two strings
        ("defaults:\n      run:\n        shell: ${{ secrets.C }}\n        working-directory: ${{ secrets.C }}", 2),
        // Two fields with the same text are two strings
        ("container:\n      image: ${{ secrets.C }}\n    environment: ${{ secrets.C }}", 2),
    ] {
        let w = parse(&format!(
            "on: push\njobs:\n  j:\n    runs-on: ubuntu-latest\n    {section}\n    steps:\n      - run: echo\n"
        ));
        let mut got = 0;
        workflow_exprs(&w, &mut |_, _| got += 1);
        assert_eq!(got, n, "{section}");
    }
}

/// An alias is parsed into a string of each field which uses it, with the position of the anchor, as in Go.
#[test]
fn an_alias_in_another_field_is_visited_again() {
    let w = parse(concat!(
        "on: push\n",
        "jobs:\n",
        "  a:\n",
        "    name: &c secrets.X == 'a'\n",
        "    runs-on: ubuntu-latest\n",
        "    steps:\n",
        "      - run: echo\n",
        "  b:\n",
        "    if: *c\n",
        "    runs-on: ubuntu-latest\n",
        "    steps:\n",
        "      - run: echo\n",
    ));
    let mut conds = Vec::new();
    workflow_expr_sites(&w, &mut |site| {
        if site.cond {
            conds.push((site.job.map(|j| j.id.value.clone()), site.str.value.clone()));
        }
    });
    assert_eq!(conds, [(Some("b".to_string()), "secrets.X == 'a'".to_string())]);
    let mut secrets = 0;
    workflow_exprs(&w, &mut |_, o| {
        visit_expr_node(&o.root, |n, _, entering| {
            if entering && secret_name_of(n).is_some() {
                secrets += 1;
            }
        });
    });
    assert_eq!(secrets, 1, "the bare condition of b is scanned");
}

#[test]
fn conditions() {
    let w = parse(
        "on: push\njobs:\n  j:\n    runs-on: ubuntu-latest\n    if: |\n      github.actor == 'a' &&\n        secrets.X\n    steps:\n      - run: echo\n",
    );
    let mut pos = None;
    workflow_exprs(&w, &mut |site, o| {
        assert!(site.cond && o.cond && site.job.is_some());
        visit_expr_node(&o.root, |n, _, entering| {
            if secret_name_of(n).is_some() && entering {
                pos = Some(o.pos_of(n));
            }
        });
    });
    assert_eq!(pos, Some(Pos::new(7, 9)));
}

#[test]
fn lines() {
    let src = b"a\r\nbb\n\nc";
    assert_eq!(src_line_start(src, 1), Some(0));
    assert_eq!(src_line_start(src, 2), Some(3));
    assert_eq!(src_line_start(src, 4), Some(7));
    assert_eq!(src_line_start(src, 5), None);
    assert_eq!(src_line_start(src, 0), None);
    assert_eq!(src_line_end(src, 0), 1);
    assert_eq!(src_line_end(src, 3), 5);
    assert_eq!(src_line_end(src, 7), 8);
    assert_eq!(src_line_break(src), "\r\n");
    assert_eq!(src_line_break(b"x\n"), "\n");
    assert_eq!(expr_text_offset("a\n b\u{e9}c }}", 2, 3), 4);
    assert_eq!(expr_text_offset("a\n b\u{e9}c }}", 2, 4), 6);
    assert_eq!(expr_text_offset("a", 3, 1), 1);
}
