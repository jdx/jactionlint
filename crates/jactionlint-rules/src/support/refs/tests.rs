//! Tests of the context references and the scenarios.

use super::*;
use jactionlint_expr::parse_expression;

fn expr(src: &str) -> ExprNode {
    parse_expression(&format!("{src}}}}}")).unwrap().0
}

fn refs(src: &str) -> Vec<ExprRef> {
    let mut out = Vec::new();
    collect_expr_refs(&expr(src), None, &mut out);
    out
}

#[test]
fn chains() {
    let r =
        refs("needs.Build.outputs['V'] == 'x' && !contains(needs.*.result, 'failure') && fromJSON(env.J).a[matrix.k]");
    let names: Vec<String> = r.iter().map(ToString::to_string).collect();
    // the dynamic index comes before the receiver which is not a context, as in Go
    assert_eq!(names, ["needs.build.outputs.v", "needs.*.result", "matrix.k", "env.j"]);
    let compared = |r: &ExprRef| match &r.parent {
        Some(RefParent::Compare { kind, other: ExprNode::String { value, .. } }) => Some((*kind, value.clone())),
        _ => None,
    };
    assert_eq!(compared(&r[0]), Some((CompareOpKind::Eq, "x".to_string())));
    assert!(!r[0].negated && r[1].negated);
    assert_eq!(r[1].parent, Some(RefParent::Other));
    let r = refs("'x' != github.ref");
    assert_eq!(compared(&r[0]), Some((CompareOpKind::NotEq, "x".to_string())));
    assert_eq!(refs("github")[0].parent, None);
    let e = expr("needs[matrix.job].result");
    let (c, d, ok) = chain_of(&e);
    assert_eq!((c, d.len(), ok), (vec!["needs".to_string(), "*".into(), "result".into()], 1, true));
}

#[test]
fn covers() {
    assert!(ref_covers(&["needs"], &["needs", "build", "result"]));
    assert!(ref_covers(&["needs", "build", "result", "x"], &["needs", "build", "result"]));
    assert!(ref_covers(&["needs", "*", "result"], &["needs", "build", "result"]));
    assert!(ref_covers(&["Needs", "BUILD"], &["needs", "build"]));
    assert!(!ref_covers(&["needs", "test"], &["needs", "build"]));
}

#[test]
fn template_exprs_and_conditions() {
    let (n, ok) = parse_template_exprs("a ${{ x }} b ${{ y.z }}");
    assert_eq!((n.len(), ok), (2, true));
    let (n, ok) = parse_template_exprs("${{ x }} ${{ ( }}");
    assert_eq!((n.len(), ok), (1, false));
    let s = |v: &str| Str { value: v.to_string(), ..Default::default() };
    assert_eq!(condition_exprs(Some(&s("always() && a"))).0.len(), 1);
    assert_eq!(condition_exprs(Some(&s("${{ a }}"))).0.len(), 1);
    assert!(!condition_exprs(Some(&s("a ==="))).1);
    assert_eq!(condition_exprs(None), (Vec::new(), true));
    let (r, ok) = string_expr_refs("${{ github.event.issue.title }}");
    assert!(ok && r[0].to_string() == "github.event.issue.title");
}

#[test]
fn scenarios() {
    let push_main = Scenario { event: "push".into(), ref_: "refs/heads/main".into(), ..Default::default() };
    let tags = Scenario { event: "push".into(), ref_prefix: "refs/tags/".into(), ..Default::default() };
    let pr = Scenario { event: "pull_request".into(), ..Default::default() };
    for (sc, cond, want) in [
        (&push_main, "github.event_name == 'push'", CondTruth::True),
        (&push_main, "github.event_name != 'PUSH'", CondTruth::False),
        (&push_main, "github.ref_name == 'main' && github.ref_type == 'branch'", CondTruth::True),
        (&push_main, "startsWith(github.ref, 'refs/tags/')", CondTruth::False),
        (&push_main, "github.head_ref", CondTruth::False),
        (&push_main, "!github.head_ref || inputs.x", CondTruth::True),
        (&push_main, "inputs.x", CondTruth::Unknown),
        (&tags, "startsWith(github.ref, 'refs/tags/v')", CondTruth::Unknown),
        (&tags, "startsWith(github.ref, 'refs/')", CondTruth::True),
        (&tags, "github.ref == 'refs/heads/main'", CondTruth::False),
        (&tags, "github.ref_type == 'tag'", CondTruth::True),
        (&pr, "github.head_ref", CondTruth::Unknown),
        (&pr, "null || 0 || ''", CondTruth::False),
        (&pr, "github.event_name < 'x'", CondTruth::Unknown),
    ] {
        assert_eq!(sc.eval(&expr(cond)), want, "{cond} in {sc:?}");
    }
    let b = |v: bool, e: Option<&str>| Bool {
        value: v,
        expression: e.map(|e| Str { value: e.to_string(), ..Default::default() }),
        ..Default::default()
    };
    assert!(push_main.is_true(Some(&b(true, None))));
    assert!(push_main.is_true(Some(&b(false, Some("${{ github.event_name == 'push' }}")))));
    assert!(!push_main.is_true(Some(&b(false, Some("${{ inputs.cancel }}")))));
    assert!(!push_main.is_true(None));
}

#[test]
fn status_functions() {
    assert!(calls_status_function(&[expr("!cancelled()")], false));
    assert!(!calls_status_function(&[expr("success() && a")], false));
    assert!(calls_status_function(&[expr("Success() && a")], true));
    assert!(!calls_status_function(&[expr("a")], true));
}

fn parse(src: &str) -> Workflow {
    let (w, errs) = jactionlint_workflow::parse(src);
    assert!(errs.is_empty(), "{errs:?}");
    w.unwrap()
}

#[test]
fn workflow_and_job_refs() {
    let w = parse(
        "on:\n  push:\n  workflow_dispatch:\n    inputs:\n      x:\n        default: ${{ vars.D }}\njobs:\n  b:\n    runs-on: ubuntu-latest\n    if: needs.a.result == 'success'\n    strategy:\n      matrix:\n        v: ['${{ env.M }}']\n    steps:\n      - run: echo ${{ steps.s.outputs.o }}\n      - parallel:\n          - if: github.actor == 'me'\n            run: echo\n  a:\n    runs-on: ubuntu-latest\n    steps:\n      - run: echo ${{ ( }}\n",
    );
    let rs = workflow_refs(&w);
    assert!(rs.unknown);
    for t in [
        &["vars", "d"][..],
        &["needs", "a", "result"],
        &["env", "m"],
        &["steps", "s", "outputs", "o"],
        &["github", "actor"],
    ] {
        assert!(rs.reads(t), "{t:?}");
    }
    assert!(!rs.reads(&["secrets"]));
    let jr = job_refs(&w.jobs.as_ref().unwrap()["b"]);
    assert!(!jr.unknown && jr.reads(&["github", "actor"]) && !jr.reads(&["vars"]));
    assert_eq!(job_ids_in_order(&w), ["b", "a"]);
    assert!(has_event(&w, &["workflow_dispatch"]) && !has_event(&w, &["release"]));
    assert_eq!(webhook_events(&w, &["PUSH"]).len(), 1);
}
