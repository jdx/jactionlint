use super::*;
use crate::rules::triggers_test::{config, lint, marked_want_lines, sorted_lines};

#[test]
fn unused_workflow_input() {
    let tests: &[(&str, &str)] = &[
        (
            "dispatch input never read",
            r#"on:
  workflow_dispatch:
    inputs:
      used:
        type: string
      dry-run: # want
        type: boolean
jobs:
  j:
    runs-on: ubuntu-latest
    steps:
      - run: echo ${{ inputs.used }}
"#,
        ),
        (
            "read from the payload in github-script",
            r#"on:
  workflow_dispatch:
    inputs:
      b:
        type: string
jobs:
  j:
    runs-on: ubuntu-latest
    steps:
      - uses: actions/github-script@v9
        with:
          script: |
            console.log(context.payload.inputs.b)
"#,
        ),
        (
            "read as github.event.inputs",
            r#"on:
  workflow_dispatch:
    inputs:
      a:
        type: string
      b:
        type: string
jobs:
  j:
    runs-on: ubuntu-latest
    steps:
      - run: echo ${{ github.event.inputs.a }} ${{ github.event.inputs['b'] }}
"#,
        ),
        (
            "call input never read",
            r#"on:
  workflow_call:
    inputs:
      used:
        type: string
      Unused: # want
        type: string
jobs:
  j:
    runs-on: ubuntu-latest
    steps:
      - run: echo ${{ inputs.USED }}
"#,
        ),
        (
            "read in if, run-name, job name and a reusable workflow call",
            r#"run-name: ${{ inputs.a }}
on:
  workflow_dispatch:
    inputs:
      a:
        type: string
      b:
        type: boolean
      c:
        type: string
      d:
        type: string
jobs:
  j:
    if: inputs.b
    name: ${{ inputs.c }}
    runs-on: ubuntu-latest
    steps:
      - run: echo
  k:
    uses: ./.github/workflows/x.yml
    with:
      d: ${{ inputs.d }}
"#,
        ),
        (
            "all inputs are read at once",
            r#"on:
  workflow_dispatch:
    inputs:
      a:
        type: string
jobs:
  j:
    runs-on: ubuntu-latest
    steps:
      - run: echo '${{ toJSON(inputs) }}'
"#,
        ),
        (
            "the event payload is read by a script",
            r#"on:
  workflow_dispatch:
    inputs:
      a:
        type: string
jobs:
  j:
    runs-on: ubuntu-latest
    steps:
      - run: jq .inputs "$GITHUB_EVENT_PATH"
"#,
        ),
        (
            "dynamic access",
            r#"on:
  workflow_dispatch:
    inputs:
      a:
        type: string
jobs:
  j:
    runs-on: ubuntu-latest
    steps:
      - run: echo ${{ inputs[matrix.name] }}
"#,
        ),
    ];
    for (what, src) in tests {
        let want = marked_want_lines(src);
        assert_eq!(sorted_lines(&lint(&[&FACTORY], Some(config("profile: pedantic\n")), src)), want, "{what}");
    }
}
