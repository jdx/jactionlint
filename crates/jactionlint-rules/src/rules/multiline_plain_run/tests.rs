//! The tests of rule_multiline_plain_run_test.go.

use super::*;
use crate::support::testing::{lines, lint, lint_with_syntax_errors};

const CFG: &str = "rules:\n  multiline-plain-run: error\n";
const HEAD: &str = "on: push\njobs:\n  a:\n    runs-on: ubuntu-latest\n    steps:\n";

fn step(run: &str) -> String {
    format!("{HEAD}      - {run}")
}

fn findings(src: &str) -> Vec<jactionlint_core::Error> {
    lint(&FACTORY, src, Some(CFG)).into_iter().filter(|e| e.id == ID).collect()
}

/// `TestMultilinePlainRun`: the line of the first line which is a command of its own.
#[test]
fn multiline_plain_run() {
    let tests: Vec<(&str, String, &[usize])> = vec![
        ("two commands", step("run: echo a\n          echo b\n"), &[7]),
        ("the example of the issue", step("run: echo a\n          x=1\n          echo $x\n"), &[7]),
        ("three commands", step("run: npm ci\n          npm run build\n          npm test\n"), &[7]),
        ("cd then a command", step("run: cd app\n          npm ci\n"), &[7]),
        ("on the next line of the key", step("name: x\n        run:\n          echo a\n          echo b\n"), &[9]),
        ("double quoted", step("run: \"echo a\n          echo b\"\n"), &[7]),
        ("single quoted", step("run: 'echo a\n          echo b'\n"), &[7]),
        ("after a wrapped line", step("run: git commit -m\n          'x'\n          git push\n"), &[8]),
        ("a command after the join", step("run: pip install\n          -r requirements.txt\n          pytest\n"), &[8]),
        ("an assignment after echo", step("run: echo a\n          X=1\n"), &[7]),
        ("on a windows runner with bash", "on: push\njobs:\n  a:\n    runs-on: windows-latest\n    steps:\n      - shell: bash\n        run: echo a\n          echo b\n".to_string(), &[8]),
        ("two groups, only the second is a bug", step("run: echo a\n\n          echo b\n          cat x\n"), &[9]),
        ("a line that ends with in", step("run: git checkout main\n          npm ci\n"), &[7]),
        ("a path that ends with in", step("run: ls /usr/bin\n          cat x\n"), &[7]),
        ("a line that ends with do", step("run: git push origin\n          npm test\n"), &[7]),
        ("assignments before a command", step("run: FOO=1 npm ci\n          npm test\n"), &[7]),
        ("a wrapper before a command", step("run: time npm ci\n          npm test\n"), &[7]),
        ("an assignment before sudo", step("run: DEBIAN_FRONTEND=noninteractive sudo\n          apt-get install x\n"), &[]),
        ("an assignment before docker", step("run: FOO=1 docker run --rm image\n          git status\n"), &[]),
        ("env before ssh", step("run: env FOO=1 ssh host\n          git status\n"), &[]),
        ("time before docker", step("run: time docker run x\n          git status\n"), &[]),
        ("export takes assignments", step("run: export A=1\n          B=2\n"), &[]),
        ("unset takes names", step("run: unset A\n          B=2\n"), &[]),
        ("options", step("run: docker build\n          --tag x\n          --file Dockerfile\n          .\n"), &[]),
        ("after a pipe", step("run: echo x |\n          sort\n"), &[]),
        ("after an and", step("run: cd x &&\n          npm ci &&\n          npm test\n"), &[]),
        ("after a backslash", step("run: echo x \\\n          && echo y\n"), &[]),
        ("before an operator", step("run: echo x\n          && echo y\n"), &[]),
        ("a redirect", step("run: echo x\n          >> $GITHUB_OUTPUT\n"), &[]),
        ("make with variables", step("run: make test\n          CC=gcc exec=no\n"), &[]),
        ("an expression over lines", step("run: echo ${{ a &&\n          b }}\n"), &[]),
        ("an expression over lines starting with a context", step("run: node x.js \"${{\n          github.sha }}\"\n"), &[]),
        ("a quote left open", step("run: echo \"one\n          echo two\"\n"), &[]),
        ("a bracket left open", step("run: echo $(cat\n          git x)\n"), &[]),
        ("a launcher", step("run: docker run --rm image\n          git status\n"), &[]),
        ("ssh", step("run: ssh host\n          git status\n"), &[]),
        ("sudo", step("run: sudo\n          apt-get install x\n"), &[]),
        ("find", step("run: find . -name x\n          rm y\n"), &[]),
        ("arguments that are paths", step("run: cp\n          a b\n"), &[]),
        ("an unknown first word", step("run: ./build.sh\n          echo x\n"), &[]),
        ("a script as the first word", step("run: scripts/x\n          git\n"), &[]),
        ("a flag", step("run: git log\n          -n 3\n"), &[]),
        ("a command in an argument", step("run: echo a b\n          c\n"), &[]),
        ("make with a target", step("run: make\n          test\n"), &[]),
        ("literal block", step("run: |\n          echo a\n          echo b\n"), &[]),
        ("folded block", step("run: >\n          echo a\n          echo b\n"), &[]),
        ("one line", step("run: echo a; echo b\n"), &[]),
        ("python", step("run: echo a\n          echo b\n        shell: python\n"), &[]),
        ("blank line keeps the line break", step("run: echo a\n\n          echo b\n"), &[]),
    ];
    for (what, src, want) in tests {
        assert_eq!(lines(&lint(&FACTORY, &src, Some(CFG)), ID), want, "{what}");
    }
}

/// `TestMultilinePlainRunPosition`.
#[test]
fn position() {
    let errs = findings(&step("run: echo \"é\"\n          echo b\n"));
    assert_eq!(errs.len(), 1, "{errs:?}");
    assert_eq!((errs[0].line, errs[0].column, errs[0].end_line, errs[0].end_column), (7, 11, 7, 17));
}

/// `TestMultilinePlainRunMessage`.
#[test]
fn message() {
    let tests: &[(&str, &str, &str, &str)] = &[
        ("folded text", "echo a\n          echo b", "runs the single command `echo a echo b`", ""),
        ("single quoted quote", "'echo ''a'' b\n          echo c'", "`echo 'a' b echo c`", "''"),
        (
            "blank line",
            "echo a\n\n          echo b\n          echo c",
            "joins the lines of each group between blank lines into one line",
            "folds its",
        ),
        ("escape", "\"echo a\\tb\n          echo c\"", "the double quoted scalar has escapes", "blank line"),
    ];
    for (what, run, want, not_want) in tests {
        let errs = findings(&step(&format!("run: {run}\n")));
        assert_eq!(errs.len(), 1, "{what}: {errs:?}");
        let m = &errs[0].message;
        assert!(m.contains(want) && (not_want.is_empty() || !m.contains(not_want)), "{what}: message is {m:?}");
    }
}

#[test]
fn whole_message() {
    let errs = findings(&step("run: echo a\n          echo b\n"));
    assert_eq!(
        errs[0].message,
        "this \"run:\" is not a block scalar, so YAML folds its 2 lines into one line and the shell runs the single command `echo a echo b`. write `run: |` to keep the lines"
    );
    let long = format!("run: echo {}\n          echo b\n", "x".repeat(100));
    let errs = findings(&step(&long));
    assert!(errs[0].message.contains(&format!("`echo {}...`", "x".repeat(72))), "{}", errs[0].message);
}

/// `TestMultilinePlainRunAssignmentOnlyLine`: an assignment-only line gives its variables to the command of the next
/// line, so it does not start a command.
#[test]
fn assignment_only_line() {
    for run in ["FOO=1\n          make", "FOO=1 BAR=2\n          npm ci", "export A=1\n          B=2"] {
        assert_eq!(findings(&step(&format!("run: {run}\n"))).len(), 0, "{run}");
    }
}

/// `TestMultilinePlainRunOpenSubstitution`: what is left open at the end of a line belongs to the next line.
#[test]
fn open_substitution() {
    for run in ["echo `date\n          npm ci`", "echo $(date\n          npm ci)", "echo ${{ a\n          npm ci }}"] {
        assert_eq!(findings(&step(&format!("run: {run}\n"))).len(), 0, "{run}");
    }
}

/// `TestMultilinePlainRunQuoteOnlyLine`: a line that only holds the quote of a quoted scalar is folded into a space,
/// it is not a blank line.
#[test]
fn quote_only_line() {
    let errs = findings(&step("run: \"\n          echo a\n          npm ci\n          \"\n"));
    assert_eq!(errs.len(), 1, "{errs:?}");
    assert!(
        !errs[0].message.contains("blank line") && errs[0].message.contains("`echo a npm ci`"),
        "{}",
        errs[0].message
    );
    assert!(errs[0].fix.is_some(), "the fix is expected: {:?}", errs[0].no_fix);
    // a real blank line is one
    let errs = findings(&step("run: \"echo a\n\n          npm ci\n          npm test\"\n"));
    assert!(errs.len() == 1 && errs[0].message.contains("blank line") && errs[0].fix.is_none(), "{errs:?}");
}

/// `fixAndLint` of rule_batch_a_helpers_test.go: the source with the fixes of the findings applied, and the findings of
/// the result.
fn fix_and_lint(src: &str) -> (String, Vec<jactionlint_core::Error>) {
    let errs = findings(src);
    let (out, n) = jactionlint_fix::engine::apply_fixes(src.as_bytes(), &errs, jactionlint_fix::engine::FixMode::Safe);
    if n == 0 {
        return (src.to_string(), errs);
    }
    let out = String::from_utf8(out).unwrap();
    let left = findings(&out);
    (out, left)
}

/// `TestMultilinePlainRunFix`.
#[test]
fn fix() {
    let tests: &[(&str, &str, &str)] = &[
        (
            "plain",
            "      - run: echo a\n          npm ci\n          npm test\n",
            "      - run: |\n          echo a\n          npm ci\n          npm test\n",
        ),
        (
            "a quote on a line of its own",
            "      - run: \"\n          echo a\n          npm ci\n          \"\n",
            "      - run: |\n          echo a\n          npm ci\n",
        ),
        (
            "deeper lines are aligned",
            "      - run: npm ci\n            npm test\n",
            "      - run: |\n          npm ci\n          npm test\n",
        ),
        (
            "key without a dash",
            "      - name: x\n        run: echo a\n          echo b\n",
            "      - name: x\n        run: |\n          echo a\n          echo b\n",
        ),
        (
            "double quoted",
            "      - run: \"echo a\n          echo b\"\n",
            "      - run: |\n          echo a\n          echo b\n",
        ),
        (
            "single quoted with a quote",
            "      - run: 'echo ''a\n          echo b'\n",
            "      - run: |\n          echo 'a\n          echo b\n",
        ),
        (
            "followed by a key",
            "      - run: echo a\n          echo b\n        env:\n          X: y\n",
            "      - run: |\n          echo a\n          echo b\n        env:\n          X: y\n",
        ),
        (
            "more steps",
            "      - run: echo a\n          echo b\n      - run: echo c\n",
            "      - run: |\n          echo a\n          echo b\n      - run: echo c\n",
        ),
        ("a declaration with more assignments", "      - run: export A=1\n          B=2\n          echo x\n", ""),
        ("a wrapped line next to commands", "      - run: make test\n          CC=gcc\n          echo x\n", ""),
        ("a wrapped argument next to commands", "      - run: git commit -m\n          'x'\n          git push\n", ""),
        ("the value is on the next line", "      - run:\n          echo a\n          echo b\n", ""),
        ("a comment follows", "      - run: echo a\n          echo b # c\n", ""),
        ("escape in double quotes", "      - run: \"echo a\\tx\n          echo b\"\n", ""),
        ("blank line", "      - run: echo a\n          echo b\n\n          echo c\n", ""),
        ("flow mapping", "      - {run: \"echo a\n          echo b\"}\n", ""),
    ];
    for (what, input, want) in tests {
        let src = format!("{HEAD}{input}");
        let errs = findings(&src);
        assert_eq!(errs.len(), 1, "{what}: {errs:?}");
        if want.is_empty() {
            assert!(errs[0].fix.is_none() && errs[0].no_fix.is_some(), "{what}: want no fix and a reason: {errs:?}");
            continue;
        }
        let f = errs[0].fix.as_ref().unwrap();
        assert!(!f.unsafe_ && f.description == "Write the script as a block scalar", "{what}: {f:?}");
        let (out, left) = fix_and_lint(&src);
        assert_eq!(out, format!("{HEAD}{want}"), "{what}");
        assert!(left.is_empty(), "{what}: {left:?}");
        // the value of the script has the lines of the scalar
        assert!(jactionlint_workflow::parse(&out).0.is_some(), "{what}: the result does not parse");
    }
    // the line breaks of the file
    let src = format!("{HEAD}      - run: echo a\n          npm ci\n").replace('\n', "\r\n");
    let (out, _) = fix_and_lint(&src);
    assert_eq!(out, format!("{HEAD}      - run: |\n          echo a\n          npm ci\n").replace('\n', "\r\n"));
}

const FIX_SHAPE_REASON: &str = "the fix is offered only when every line is a complete command that starts with a well-known command (no assignment, operator, open quote or bracket, heredoc or backslash), and this script is not like that. add `|` after `run:` and put each command on its own line by hand";

/// `TestMultilinePlainRunNoFixReasons`.
#[test]
fn no_fix_reasons() {
    let tests = [
        (
            "blank line",
            "echo a\n\n          echo b\n          echo c",
            "the script has a blank line, which YAML keeps as a line break, so the fix is not exact. add `|` by hand",
        ),
        ("lines that continue", "make test\n          CC=gcc\n          echo x", FIX_SHAPE_REASON),
    ];
    for (what, run, want) in tests {
        let errs = findings(&step(&format!("run: {run}\n")));
        assert!(errs.len() == 1 && errs[0].fix.is_none(), "{what}: {errs:?}");
        let why = errs[0].no_fix.as_ref().unwrap();
        assert_eq!(why.code, NoFixCode::UnsupportedShape, "{what}");
        assert_eq!(why.reason, want, "{what}");
    }
}

/// `TestMultilinePlainRunMustNotBeFixed`: the finding for each of them is right or not reported; the fix refuses them,
/// which is better than a wrong rewrite.
#[test]
fn must_not_be_fixed() {
    let tests = [
        ("an assignment line", "echo a\n          x=1\n          echo $x"),
        ("an assignment before the command", "FOO=1 npm ci\n          npm test"),
        ("a declaration", "export A=1\n          B=2\n          echo x"),
        ("an open quote in a line", "echo \"a\n          npm ci\n          npm test"),
        ("an open bracket", "echo $(cat\n          npm ci\n          npm test)"),
        ("an open substitution", "echo `cat\n          npm ci`\n          npm test"),
        ("a heredoc", "cat <<EOF\n          npm ci\n          npm test"),
        ("a backslash at the end", "echo a \\\n          npm ci\n          npm test"),
        ("an operator at the end", "echo a &&\n          npm ci\n          npm test"),
        ("a keyword at the end", "echo a; then\n          npm ci\n          npm test"),
        ("a command that is not in the list", "echo a\n          ./build.sh\n          npm test"),
        ("a shell", "echo a\n          bash x.sh\n          npm test"),
        ("a wrapper", "echo a\n          time npm ci\n          npm test"),
        ("an escape", "\"echo a\\tb\n          npm ci\n          npm test\""),
        ("a comment", "echo a\n          npm ci # x\n          npm test"),
        ("a blank line", "echo a\n\n          npm ci\n          npm test"),
    ];
    for (what, run) in tests {
        // a comment ends the plain scalar, and the lines after it are not YAML
        let src = step(&format!("run: {run}\n"));
        if jactionlint_workflow::parse(&src).0.is_none() {
            continue;
        }
        let errs = lint_with_syntax_errors(&FACTORY, &src, Some(CFG));
        for e in errs.into_iter().filter(|e| e.id == ID) {
            assert!(e.fix.is_none(), "{what}: the fix must be refused: {:?}", e.fix);
            assert!(
                e.no_fix.as_ref().is_some_and(|w| !w.reason.is_empty()),
                "{what}: a finding without a fix says why"
            );
        }
    }
}
