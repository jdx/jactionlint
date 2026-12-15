use super::*;
use crate::rules::triggers_test::{config, lint, marked_want_lines, sorted_lines};

#[test]
fn unused_needs() {
    let tests: &[(&str, &str)] = &[
        (
            "already needed through another job",
            r#"on: push
jobs:
  a:
    runs-on: ubuntu-latest
    steps:
      - run: echo
  b:
    needs: a
    runs-on: ubuntu-latest
    steps:
      - run: echo
  c:
    needs:
      - a # want
      - b
    runs-on: ubuntu-latest
    steps:
      - run: echo
"#,
        ),
        (
            "through two jobs and in flow style",
            r#"on: push
jobs:
  a:
    runs-on: ubuntu-latest
    steps:
      - run: echo
  b:
    needs: a
    if: github.ref == 'refs/heads/main'
    runs-on: ubuntu-latest
    steps:
      - run: echo
  c:
    needs: [b]
    runs-on: ubuntu-latest
    steps:
      - run: echo
  d:
    needs: [a, c]
    runs-on: ubuntu-latest
    steps:
      - run: echo
"#,
        ),
        (
            "the output of the job is read",
            r#"on: push
jobs:
  a:
    runs-on: ubuntu-latest
    outputs:
      v: 1
    steps:
      - run: echo
  b:
    needs: a
    runs-on: ubuntu-latest
    steps:
      - run: echo
  c:
    needs: [a, b]
    runs-on: ubuntu-latest
    steps:
      - run: echo ${{ needs.a.outputs.v }}
"#,
        ),
        (
            "the result of the job is read",
            r#"on: push
jobs:
  a:
    runs-on: ubuntu-latest
    steps:
      - run: echo
  b:
    needs: a
    runs-on: ubuntu-latest
    steps:
      - run: echo
  c:
    needs: [a, b]
    if: always() && needs.a.result == 'success'
    runs-on: ubuntu-latest
    steps:
      - run: echo
"#,
        ),
        (
            "the other job runs even if the first one failed",
            r#"on: push
jobs:
  a:
    runs-on: ubuntu-latest
    steps:
      - run: echo
  b:
    needs: a
    if: always()
    runs-on: ubuntu-latest
    steps:
      - run: echo
  c:
    needs: [a, b]
    runs-on: ubuntu-latest
    steps:
      - run: echo
"#,
        ),
        (
            "needed only for the order",
            r#"on: push
jobs:
  a:
    runs-on: ubuntu-latest
    steps:
      - run: echo
  b:
    runs-on: ubuntu-latest
    steps:
      - run: echo
  c:
    needs: [a, b]
    runs-on: ubuntu-latest
    steps:
      - run: echo
"#,
        ),
    ];
    for (what, src) in tests {
        let want = marked_want_lines(src);
        let want = if *what == "through two jobs and in flow style" { vec!["19".to_string()] } else { want };
        assert_eq!(sorted_lines(&lint(&[&FACTORY], Some(config("profile: pedantic\n")), src)), want, "{what}");
    }
}
