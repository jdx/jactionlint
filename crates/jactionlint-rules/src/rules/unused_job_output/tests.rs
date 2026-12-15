use super::*;
use crate::rules::triggers_test::{config, lint, marked_want_lines, sorted_lines};

#[test]
fn unused_job_output() {
    let tests: &[(&str, &str)] = &[
        (
            "never read",
            r#"on: push
jobs:
  build:
    runs-on: ubuntu-latest
    outputs:
      version: ${{ steps.v.outputs.version }} # want
      used: ${{ steps.v.outputs.used }}
    steps:
      - id: v
        run: echo "version=1" >> "$GITHUB_OUTPUT"
  test:
    needs: build
    runs-on: ubuntu-latest
    steps:
      - run: echo ${{ needs.build.outputs.used }}
"#,
        ),
        (
            "read in if, env, with, matrix and runs-on",
            r#"on: push
jobs:
  build:
    runs-on: ubuntu-latest
    outputs:
      a: ${{ steps.v.outputs.a }}
      b: ${{ steps.v.outputs.b }}
      c: ${{ steps.v.outputs.c }}
      d: ${{ steps.v.outputs.d }}
      e: ${{ steps.v.outputs.e }}
    steps:
      - id: v
        run: echo
  test:
    needs: build
    if: needs.build.outputs.a == 'yes'
    runs-on: ${{ needs.build.outputs.b }}
    strategy:
      matrix:
        os: ${{ fromJSON(needs.build.outputs.c) }}
    env:
      D: ${{ needs['build'].outputs.d }}
    steps:
      - uses: actions/checkout@v4
        with:
          ref: ${{ needs.build.outputs.e }}
"#,
        ),
        (
            "whole outputs object is read",
            r#"on: push
jobs:
  build:
    runs-on: ubuntu-latest
    outputs:
      a: x
      b: y
    steps:
      - run: echo
  test:
    needs: build
    runs-on: ubuntu-latest
    steps:
      - run: echo '${{ toJSON(needs.build.outputs) }}'
"#,
        ),
        (
            "whole needs object is read",
            r#"on: push
jobs:
  build:
    runs-on: ubuntu-latest
    outputs:
      a: x
    steps:
      - run: echo
  test:
    needs: build
    runs-on: ubuntu-latest
    steps:
      - run: echo '${{ toJSON(needs) }}'
"#,
        ),
        (
            "dynamic job name",
            r#"on: push
jobs:
  build:
    runs-on: ubuntu-latest
    outputs:
      a: x
    steps:
      - run: echo
  test:
    needs: build
    runs-on: ubuntu-latest
    steps:
      - run: echo '${{ needs[format('b{0}', 'uild')].outputs.a }}'
"#,
        ),
        (
            "workflow_call output",
            r#"on:
  workflow_call:
    outputs:
      version:
        value: ${{ jobs.build.outputs.version }}
jobs:
  build:
    runs-on: ubuntu-latest
    outputs:
      version: 1
    steps:
      - run: echo
"#,
        ),
        (
            "unused in a reusable workflow",
            r#"on:
  workflow_call:
    outputs:
      version:
        value: ${{ jobs.build.outputs.version }}
jobs:
  build:
    runs-on: ubuntu-latest
    outputs:
      version: 1
      other: 2 # want
    steps:
      - run: echo
"#,
        ),
        (
            "a different job with the same output name",
            r#"on: push
jobs:
  a:
    runs-on: ubuntu-latest
    outputs:
      x: 1 # want
    steps:
      - run: echo
  b:
    needs: a
    runs-on: ubuntu-latest
    outputs:
      x: 2
    steps:
      - run: echo
  c:
    needs: b
    runs-on: ubuntu-latest
    steps:
      - run: echo ${{ needs.b.outputs.x }}
"#,
        ),
        (
            "an expression that does not parse hides references",
            r#"on: push
jobs:
  build:
    runs-on: ubuntu-latest
    outputs:
      a: x
    steps:
      - run: echo ${{ needs.build.outputs.a == }}
"#,
        ),
    ];
    for (what, src) in tests {
        let want = marked_want_lines(src);
        assert_eq!(
            sorted_lines(&lint(&[&FACTORY], Some(config("rules:\n  unused-job-output: error\n")), src)),
            want,
            "{what}"
        );
    }
}
