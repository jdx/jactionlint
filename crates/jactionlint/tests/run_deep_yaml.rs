//! `jactionlint run` on YAML nested about as deep as the reader accepts (10,000 levels). Loading the metadata of a
//! local action and converting a matrix value recurse once per level, more than the main thread or a thread with the
//! default stack holds; the command and the threads of `--parallel` have a big stack (`jactionlint_core::stack`), so
//! the run goes on instead of aborting. Skipped where steps do not run, as the other tests of `run`.
#![cfg(unix)]

mod common;

use common::run::action_repo;

/// A block sequence nested 9,990 levels deep, on one line: `- - - … x`.
fn nested() -> String {
    format!("{}x", "- ".repeat(9_990))
}

const ACTION_WORKFLOW: &str = "on: push
jobs:
  a:
    runs-on: self-hosted
    steps:
      - uses: ./.github/actions/deep
  b:
    runs-on: self-hosted
    steps:
      - uses: ./.github/actions/deep
";

/// A composite action whose metadata nests a value about 10,000 levels deep where the runner reads any value: the
/// default of an input. The runner reads it, then refuses the action, whose defaults must be strings.
fn deep_action() -> String {
    format!(
        "name: deep
inputs:
  deep:
    default:
      - {}
runs:
  using: composite
  steps:
    - run: echo \"ran the deep action\"
      shell: bash
",
        nested()
    )
}

#[test]
fn a_local_action_with_deep_metadata_is_refused() {
    let Some(r) = action_repo(ACTION_WORKFLOW, &[(".github/actions/deep/action.yml", &deep_action())]) else {
        return;
    };
    for args in [&[][..], &["--parallel", "2"][..]] {
        let out = r.must_run(1, args);
        let refused = "action.yml: expected scalar node for string value but found sequence node with \"!!seq\" tag";
        assert_eq!(out.matches(&format!("error: {refused}")).count(), 2, "{args:?}\n{out}");
        assert!(!out.contains("ran the deep action") && !out.contains("overflowed its stack"), "{out}");
    }
}

#[test]
fn a_deep_matrix_value_runs_in_parallel_cells() {
    let wf = format!(
        "on: push
jobs:
  j:
    runs-on: self-hosted
    strategy:
      matrix:
        n: [1, 2]
        deep:
          - {}
    steps:
      - run: echo \"cell ${{{{ matrix.n }}}} got ${{{{ toJSON(matrix.deep) != '' }}}}\"
",
        nested()
    );
    let Some(r) = action_repo(&wf, &[]) else {
        return;
    };
    for args in [&[][..], &["--parallel", "2"][..]] {
        let out = r.must_run(0, args);
        assert!(out.contains("cell 1 got true") && out.contains("cell 2 got true"), "{args:?}\n{out}");
    }
}
