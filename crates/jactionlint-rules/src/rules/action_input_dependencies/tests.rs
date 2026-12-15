//! The tests of rule_action_input_dependencies_test.go.

use super::*;
use crate::pass::Visitor;

const HEAD: &str = "on: push\njobs:\n  t:\n    runs-on: ubuntu-latest\n    steps:\n";

/// The findings as `line:col: message [id]`.
fn lint(src: &str) -> Vec<(usize, String, String)> {
    let (w, errs) = jactionlint_workflow::parse(src);
    assert!(errs.is_empty(), "{errs:?}");
    let mut r = RuleActionInputDependencies::new();
    let mut v = Visitor::new();
    v.add_pass(&mut r);
    v.visit(&w.unwrap()).unwrap();
    r.base.take_errs().into_iter().map(|e| (e.line, e.id, e.message)).collect()
}

/// The lines which end with "# want" are the ones reported.
#[test]
fn rule_action_input_dependencies() {
    for (what, body) in [
        (
            "run-id without a token",
            "      - uses: actions/download-artifact@v4\n        with:\n          name: a\n          run-id: ${{ github.event.workflow_run.id }} # want\n",
        ),
        (
            "repository without a token",
            "      - uses: actions/download-artifact@v4\n        with:\n          repository: o/r # want\n",
        ),
        (
            "both without a token",
            "      - uses: actions/download-artifact@v5\n        with:\n          run-id: 123 # want\n          repository: o/r # want\n",
        ),
        (
            "pinned with a comment",
            "      - uses: actions/download-artifact@d3f86a106a0bac45b974a628896c90dbdf5c8093 # v4.3.0\n        with:\n          run-id: 123 # want\n",
        ),
        (
            "full version",
            "      - uses: actions/download-artifact@v4.1.8\n        with:\n          run-id: 123 # want\n",
        ),
        (
            "with a token",
            "      - uses: actions/download-artifact@v4\n        with:\n          run-id: 123\n          github-token: ${{ secrets.PAT }}\n",
        ),
        (
            "the default run",
            "      - uses: actions/download-artifact@v4\n        with:\n          run-id: ${{ github.run_id }}\n          repository: ${{ github.repository }}\n",
        ),
        ("neither", "      - uses: actions/download-artifact@v4\n        with:\n          name: a\n"),
        (
            "an old version has no such inputs",
            "      - uses: actions/download-artifact@v3\n        with:\n          run-id: 123\n",
        ),
        (
            "a with that is an expression",
            "      - uses: actions/download-artifact@v4\n        with: ${{ fromJSON(inputs.with) }}\n",
        ),
        (
            "a with with an insert key may give the token",
            "      - uses: actions/download-artifact@v4\n        with:\n          run-id: 123\n          ${{ insert }}: ${{ matrix.inputs }}\n",
        ),
        (
            "a retry with an insert key may give the timeout",
            "      - uses: nick-fields/retry@v3\n        with:\n          command: make\n          ${{ insert }}: ${{ matrix.inputs }}\n",
        ),
        (
            "a retry with a with that is one expression",
            "      - uses: nick-fields/retry@v3\n        with: ${{ fromJSON(inputs.with) }}\n",
        ),
        (
            "a branch is not judged",
            "      - uses: actions/download-artifact@main\n        with:\n          run-id: 123\n",
        ),
        (
            "name and artifact ids",
            "      - uses: actions/download-artifact@v4\n        with:\n          name: a\n          artifact-ids: 1,2 # want\n",
        ),
        (
            "only artifact ids",
            "      - uses: actions/download-artifact@v4\n        with:\n          artifact-ids: 1,2\n",
        ),
        (
            "no timeout",
            "      - uses: nick-fields/retry@v3 # want\n        with:\n          max_attempts: 3\n          command: make\n",
        ),
        ("no with", "      - uses: nick-fields/retry@v2 # want\n"),
        (
            "minutes",
            "      - uses: nick-fields/retry@v3\n        with:\n          timeout_minutes: 5\n          command: make\n",
        ),
        (
            "seconds",
            "      - uses: nick-fields/retry@v3\n        with:\n          timeout_seconds: 30\n          command: make\n",
        ),
        (
            "both",
            "      - uses: nick-fields/retry@v3\n        with:\n          timeout_minutes: 5\n          timeout_seconds: 30 # want\n          command: make\n",
        ),
        (
            "a timeout from an expression",
            "      - uses: nick-fields/retry@v3\n        with:\n          timeout_minutes: ${{ inputs.minutes }}\n          timeout_seconds: ${{ inputs.seconds }}\n          command: make\n",
        ),
        (
            "a timeout from a variable and none other",
            "      - uses: nick-fields/retry@v3\n        with:\n          timeout_minutes: ${{ vars.T }}\n          command: make\n",
        ),
        (
            "a pinned retry without a comment is not judged",
            "      - uses: nick-fields/retry@7152eba30c6575329ac0576536151aca5a72780e\n        with:\n          command: make\n",
        ),
        (
            "neither identity",
            "      - uses: google-github-actions/auth@v2 # want\n        with:\n          project_id: p\n",
        ),
        (
            "both identities",
            "      - uses: google-github-actions/auth@v2\n        with:\n          workload_identity_provider: projects/1/x\n          credentials_json: ${{ secrets.K }}\n",
        ),
        (
            "both identities written out",
            "      - uses: google-github-actions/auth@v2\n        with:\n          workload_identity_provider: projects/1/x\n          credentials_json: '{\"a\": 1}' # want\n",
        ),
        (
            "workload identity",
            "      - uses: google-github-actions/auth@v3\n        with:\n          workload_identity_provider: projects/1/x\n",
        ),
        (
            "a key",
            "      - uses: google-github-actions/auth@v3\n        with:\n          credentials_json: ${{ secrets.K }}\n",
        ),
        ("auth v1 is judged", "      - uses: google-github-actions/auth@v1 # want\n"),
        (
            "allow and deny",
            "      - uses: actions/dependency-review-action@v4\n        with:\n          allow-licenses: MIT\n          deny-licenses: GPL-3.0 # want\n",
        ),
        ("allow", "      - uses: actions/dependency-review-action@v4\n        with:\n          allow-licenses: MIT\n"),
        (
            "deny",
            "      - uses: actions/dependency-review-action@v4\n        with:\n          deny-licenses: GPL-3.0\n",
        ),
        (
            "one is empty",
            "      - uses: actions/dependency-review-action@v4\n        with:\n          allow-licenses: MIT\n          deny-licenses: ''\n",
        ),
        ("another action", "      - uses: actions/cache@v4\n        with:\n          path: a\n          key: b\n"),
        ("a local action", "      - uses: ./.github/actions/x\n        with:\n          run-id: 1\n"),
    ] {
        let src = format!("{HEAD}{body}");
        let want: Vec<usize> =
            src.lines().enumerate().filter(|(_, l)| l.ends_with("# want")).map(|(i, _)| i + 1).collect();
        let mut have: Vec<usize> = lint(&src)
            .iter()
            .map(|(l, id, _)| {
                assert!(id == "missing-action-input" || id == "conflicting-action-inputs", "{id}");
                *l
            })
            .collect();
        have.sort();
        assert_eq!(have, want, "{what}");
    }
}

#[test]
fn messages() {
    for (body, id, want) in [
        (
            "      - uses: actions/download-artifact@v4\n        with:\n          run-id: 1\n",
            "missing-action-input",
            r#"input "run-id" of action "actions/download-artifact@v4" needs "github-token", without it the action ignores it and downloads from the current run. add "github-token""#,
        ),
        (
            "      - uses: nick-fields/retry@v3\n        with:\n          command: make\n",
            "missing-action-input",
            r#"missing input: action "nick-fields/retry@v3" needs "timeout_minutes" or "timeout_seconds", the action fails with "Must specify either timeout_minutes or timeout_seconds inputs". give one of them"#,
        ),
        (
            "      - uses: actions/dependency-review-action@v4\n        with:\n          allow-licenses: MIT\n          deny-licenses: GPL-3.0\n",
            "conflicting-action-inputs",
            r#"inputs "allow-licenses" and "deny-licenses" of action "actions/dependency-review-action@v4" exclude each other, the action raises an error. give only one of "allow-licenses" and "deny-licenses""#,
        ),
    ] {
        let errs = lint(&format!("{HEAD}{body}"));
        assert_eq!(errs.len(), 1, "{errs:?}");
        assert_eq!((errs[0].1.as_str(), errs[0].2.as_str()), (id, want));
    }
}

/// `TestInputDependencyTable`.
#[test]
fn input_dependency_table() {
    for (name, e) in INPUT_DEPENDENCY_TABLE {
        assert!(
            *name == go_to_lower(name) && e.min_major >= 1 && e.source.starts_with("https://") && !e.rules.is_empty(),
            "{name}: incomplete entry"
        );
        for r in e.rules {
            assert!(r.inputs.len() >= 2 && !r.effect.is_empty(), "{name}: incomplete rule");
            for i in r.inputs {
                assert_eq!(*i, go_to_lower(i), "{name}: input {i:?} must be lower case");
            }
        }
    }
    for (key, want) in [
        ("actions/download-artifact@v4", true),
        ("Actions/Download-Artifact@v8", true),
        ("actions/download-artifact@v3", false),
        ("actions/download-artifact@main", false),
        ("actions/cache@v4", false),
    ] {
        assert_eq!(known_input_dependencies(key), want, "{key}");
    }
}
