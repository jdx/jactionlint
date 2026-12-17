use jactionlint_core::Error;

use super::*;
use crate::pass::Visitor;

fn lint(src: &str) -> Vec<Error> {
    let (w, errs) = jactionlint_workflow::parse(src);
    assert!(errs.is_empty(), "{errs:?}");
    let mut r = RuleEnvironmentFileRedirect::new(Some(src.as_bytes()));
    let mut v = Visitor::new();
    v.add_pass(&mut r);
    v.visit(&w.unwrap()).unwrap();
    r.base.take_errs()
}

fn step(run: &str) -> String {
    format!("on: push\njobs:\n  a:\n    runs-on: ubuntu-latest\n    steps:\n      - run: {run}")
}

fn block(lines: &[&str]) -> String {
    let mut s = "|\n".to_string();
    for l in lines {
        s.push_str(&format!("          {l}\n"));
    }
    s
}

#[test]
fn environment_file_redirect() {
    let tests: Vec<(&str, String, &[usize])> = vec![
        ("append to GITHUB_OUTPUT", step("echo \"a=b\" >> GITHUB_OUTPUT\n"), &[6]),
        ("truncate GITHUB_ENV", step("echo \"a=b\" > GITHUB_ENV\n"), &[6]),
        ("GITHUB_PATH", step("echo /x >> GITHUB_PATH\n"), &[6]),
        ("GITHUB_STEP_SUMMARY", step("echo '# t' >> GITHUB_STEP_SUMMARY\n"), &[6]),
        ("GITHUB_STATE", step("echo a=b >> GITHUB_STATE\n"), &[6]),
        ("quoted word", step("echo a=b >> \"GITHUB_OUTPUT\"\n"), &[6]),
        ("single quoted word", step("echo a=b >> 'GITHUB_OUTPUT'\n"), &[6]),
        ("stderr", step("echo a=b 2>> GITHUB_OUTPUT\n"), &[6]),
        ("tee", step("echo a=b | tee -a GITHUB_OUTPUT\n"), &[6]),
        ("tee without -a", step("echo a=b | tee GITHUB_ENV\n"), &[6]),
        ("group", step(&block(&["{ echo a=b; echo c=d; } >> GITHUB_OUTPUT"])), &[7]),
        ("heredoc", step(&block(&["cat <<EOF >> GITHUB_OUTPUT", "a=b", "EOF"])), &[7]),
        ("in a condition", step(&block(&["if true; then", "  echo a=b >> GITHUB_OUTPUT", "fi"])), &[8]),
        ("two", step(&block(&["echo a=b >> GITHUB_OUTPUT", "echo c=d >> GITHUB_ENV"])), &[7, 8]),
        ("explicit sh", "on: push\njobs:\n  a:\n    runs-on: windows-latest\n    steps:\n      - shell: bash\n        run: echo a=b >> GITHUB_OUTPUT\n".to_string(), &[7]),
        ("variable", step("echo a=b >> $GITHUB_OUTPUT\n"), &[]),
        ("quoted variable", step("echo a=b >> \"$GITHUB_OUTPUT\"\n"), &[]),
        ("braces", step("echo a=b >> \"${GITHUB_OUTPUT}\"\n"), &[]),
        ("every file", step(&block(&["echo a=b >> \"$GITHUB_OUTPUT\"", "echo a=b >> \"$GITHUB_ENV\"", "echo /x >> \"$GITHUB_PATH\"", "echo t >> \"$GITHUB_STEP_SUMMARY\"", "echo a=b >> \"$GITHUB_STATE\""])), &[]),
        ("another name", step("echo a=b >> GITHUB_OUTPUT.txt\n"), &[]),
        ("a path", step("echo a=b >> ./GITHUB_OUTPUT\n"), &[]),
        ("argument, not a redirect", step("echo GITHUB_OUTPUT >> out.txt\n"), &[]),
        ("comment", step(&block(&["# echo a=b >> GITHUB_OUTPUT", "echo x"])), &[]),
        ("text", step("echo \"a >> GITHUB_OUTPUT\"\n"), &[]),
        ("read", step("cat < GITHUB_OUTPUT\n"), &[]),
        ("powershell", "on: push\njobs:\n  a:\n    runs-on: windows-latest\n    steps:\n      - run: echo \"a=b\" >> $env:GITHUB_OUTPUT\n".to_string(), &[]),
        ("pwsh with the bare name", "on: push\njobs:\n  a:\n    runs-on: ubuntu-latest\n    steps:\n      - shell: pwsh\n        run: echo a=b >> GITHUB_OUTPUT\n".to_string(), &[]),
        ("cmd", "on: push\njobs:\n  a:\n    runs-on: windows-latest\n    steps:\n      - shell: cmd\n        run: echo a=b >> %GITHUB_OUTPUT%\n".to_string(), &[]),
        ("truncation after an append", step(&block(&["echo a=b >> \"$GITHUB_OUTPUT\"", "echo c=d > \"$GITHUB_OUTPUT\""])), &[8]),
        ("truncation after a truncation", step(&block(&["echo a=b > \"$GITHUB_ENV\"", "echo c=d > \"$GITHUB_ENV\""])), &[8]),
        ("truncation with braces", step(&block(&["echo a=b >> ${GITHUB_OUTPUT}", "echo c=d > ${GITHUB_OUTPUT}"])), &[8]),
        ("truncation in a branch after an append", step(&block(&["echo a=b >> \"$GITHUB_OUTPUT\"", "if [ -n \"$X\" ]; then", "  echo c=d > \"$GITHUB_OUTPUT\"", "fi"])), &[9]),
        ("tee truncates", step(&block(&["echo a=b >> \"$GITHUB_OUTPUT\"", "echo c=d | tee \"$GITHUB_OUTPUT\""])), &[8]),
        ("group truncates", step(&block(&["echo a=b >> \"$GITHUB_OUTPUT\"", "{ echo c=d; echo e=f; } > \"$GITHUB_OUTPUT\""])), &[8]),
        ("three, the second truncates and the third too", step(&block(&["echo a=b >> \"$GITHUB_OUTPUT\"", "echo c=d > \"$GITHUB_OUTPUT\"", "echo e=f > \"$GITHUB_OUTPUT\""])), &[8, 9]),
        ("lone truncation", step("echo a=b > \"$GITHUB_OUTPUT\"\n"), &[]),
        ("appends", step(&block(&["echo a=b >> \"$GITHUB_OUTPUT\"", "echo c=d >> \"$GITHUB_OUTPUT\""])), &[]),
        ("tee -a", step(&block(&["echo a=b >> \"$GITHUB_OUTPUT\"", "echo c=d | tee -a \"$GITHUB_OUTPUT\""])), &[]),
        ("other files", step(&block(&["echo a=b >> \"$GITHUB_OUTPUT\"", "echo c=d > \"$GITHUB_ENV\""])), &[]),
        ("the truncation comes first", step(&block(&["echo a=b > \"$GITHUB_OUTPUT\"", "echo c=d >> \"$GITHUB_OUTPUT\""])), &[]),
        ("exclusive branches", step(&block(&["if [ -n \"$X\" ]; then", "  echo a=b >> \"$GITHUB_OUTPUT\"", "else", "  echo c=d > \"$GITHUB_OUTPUT\"", "fi"])), &[]),
        ("the earlier write is in a function", step(&block(&["f() { echo a=b >> \"$GITHUB_OUTPUT\"; }", "echo c=d > \"$GITHUB_OUTPUT\""])), &[]),
        ("the variable is set by the script", step(&block(&["GITHUB_OUTPUT=out.txt", "echo a=b >> \"$GITHUB_OUTPUT\"", "echo c=d > \"$GITHUB_OUTPUT\""])), &[]),
        ("two steps", step(&(block(&["echo a=b >> \"$GITHUB_OUTPUT\""]) + "      - run: echo c=d > \"$GITHUB_OUTPUT\"\n")), &[]),
    ];
    for (what, src, lines) in tests {
        let have: Vec<usize> = lint(&src).iter().map(|e| e.line).collect();
        assert_eq!(have, lines, "{what}");
    }
}

#[test]
fn environment_file_redirect_positions() {
    let src = "on: push\njobs:\n  a:\n    runs-on: ubuntu-latest\n    steps:\n      - run: |\n          echo \"é\" >> GITHUB_OUTPUT\n";
    let errs = lint(src);
    assert_eq!(errs.len(), 1, "{errs:?}");
    let e = &errs[0];
    assert_eq!((e.line, e.column, e.end_line, e.end_column), (7, 23, 7, 36), "{e:?}");
    assert_eq!(e.id, ID);
    assert_eq!(
        e.message,
        "writing to \"GITHUB_OUTPUT\" creates a file with that name in the working directory, because without a `$` it is not the variable: the runner never sees it, so nothing is set as an output of the step. write `\"$GITHUB_OUTPUT\"`"
    );
    assert!(e.fix.is_some(), "the fix is expected");
}

#[test]
fn environment_file_redirect_truncation_message() {
    let src = step(&block(&["echo a=b >> \"$GITHUB_OUTPUT\"", "echo c=d | tee \"$GITHUB_OUTPUT\""]));
    let errs = lint(&src);
    assert_eq!(errs.len(), 1, "{errs:?}");
    assert_eq!(
        errs[0].message,
        "`tee` without `-a` empties $GITHUB_OUTPUT before it writes, so what this script wrote to it before is lost. append with `tee -a`"
    );
}

/// `TestEnvironmentFileRedirectFix`: the fixes of the findings applied by the engine of jactionlint-fix.
#[test]
fn environment_file_redirect_fix() {
    use jactionlint_fix::engine::{FixMode, apply_fixes};
    // the result of the safe fixes ("" when there is no fix) and of all the fixes ("" when it is the same)
    let tests = [
        ("bare word", "echo a=b >> GITHUB_OUTPUT", "echo a=b >> $GITHUB_OUTPUT", ""),
        ("double quoted", "echo a=b >> \"GITHUB_ENV\"", "echo a=b >> \"$GITHUB_ENV\"", ""),
        (
            "truncation",
            "|\n          echo a=b >> \"$GITHUB_OUTPUT\"\n          echo c=d > \"$GITHUB_OUTPUT\"",
            "|\n          echo a=b >> \"$GITHUB_OUTPUT\"\n          echo c=d > \"$GITHUB_OUTPUT\"",
            "|\n          echo a=b >> \"$GITHUB_OUTPUT\"\n          echo c=d >> \"$GITHUB_OUTPUT\"",
        ),
        ("single quoted", "echo a=b >> 'GITHUB_OUTPUT'", "", ""),
    ];
    for (what, run, safe, unsafe_) in tests {
        let src = step(&format!("{run}\n"));
        let errs = lint(&src);
        for (mode, want) in [(FixMode::Safe, safe), (FixMode::Unsafe, unsafe_)] {
            let want = [want, safe, run].into_iter().find(|w| !w.is_empty()).unwrap();
            let (out, n) = apply_fixes(src.as_bytes(), &errs, mode);
            let out = String::from_utf8(out).unwrap();
            assert_eq!(out, step(&format!("{want}\n")), "{what} {mode:?}");
            if n > 0 {
                assert!(lint(&out).is_empty(), "{what} {mode:?}: findings are left: {:?}", lint(&out));
            }
        }
    }
}

/// The descriptions of the fixes and the reasons of the findings without one.
#[test]
fn environment_file_redirect_fix_fields() {
    let errs = lint(&step("echo a=b >> GITHUB_OUTPUT\n"));
    let f = errs[0].fix.as_ref().unwrap();
    assert!(!f.unsafe_ && f.description == "Write $GITHUB_OUTPUT", "{f:?}");

    let errs = lint(&step("echo a=b >> 'GITHUB_OUTPUT'\n"));
    let why = errs[0].no_fix.as_ref().unwrap();
    assert_eq!(why.code, NoFixCode::UnsupportedShape);
    assert_eq!(why.reason, "the name is quoted in a way the fix does not edit, add the $ by hand");

    let errs = lint(&step(&block(&["echo a=b >> \"$GITHUB_OUTPUT\"", "echo c=d > \"$GITHUB_OUTPUT\""])));
    let f = errs[0].fix.as_ref().unwrap();
    assert!(f.unsafe_ && f.description == "Append with >>", "{f:?}");

    for redirect in
        ["echo c=d | tee \"$GITHUB_OUTPUT\"", "echo c=d 1> \"$GITHUB_OUTPUT\"", "echo c=d >| \"$GITHUB_OUTPUT\""]
    {
        let errs = lint(&step(&block(&["echo a=b >> \"$GITHUB_OUTPUT\"", redirect])));
        assert!(errs.len() == 1 && errs[0].fix.is_none(), "{redirect}: {errs:?}");
        assert_eq!(
            errs[0].no_fix.as_ref().unwrap().reason,
            "the redirect is not a plain `>` that the fix can edit exactly, append with `>>` (or `tee -a`) by hand"
        );
    }

    // a double quoted scalar holds the `$` as it is
    let errs = lint(&step("\"echo a=b >> GITHUB_OUTPUT\"\n"));
    assert_eq!(errs[0].fix.as_ref().unwrap().edits[0].new_text, "$");
}
