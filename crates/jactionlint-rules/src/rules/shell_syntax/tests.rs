//! The tests of rule_shell_syntax_test.go.

use std::sync::Arc;

use super::*;
use crate::pass::Visitor;
use crate::rule::{RuleEnv, new_builtin_rules};
use jactionlint_config::Config;
use jactionlint_config::registry::Profile;
use jactionlint_core::Error;

fn run(w: &Workflow) -> Vec<Error> {
    let mut r = RuleShellSyntax::new();
    let mut v = Visitor::new();
    v.add_pass(&mut r);
    v.visit(w).unwrap();
    r.base.take_errs()
}

fn lint(src: &str) -> Vec<Error> {
    let (w, _) = jactionlint_workflow::parse(src);
    run(&w.expect("the workflow parses"))
}

/// `syntaxJob`: a workflow with one job on the runner and one step: the lines of the step are given after "- ".
fn job(runs_on: &str, step: &str) -> String {
    format!("on: push\njobs:\n  j:\n    runs-on: {runs_on}\n    steps:\n      - {step}")
}

#[test]
fn reported() {
    let tests = [
        ("unclosed double quote", job("ubuntu-latest", "run: |\n          echo hi\n          echo \"oops\n"), 8, "reached EOF without closing quote"),
        ("if without fi", job("ubuntu-latest", "run: |\n          if true; then\n            echo hi\n"), 7, "`if` statement must end with `fi`"),
        ("stray fi", job("ubuntu-latest", "run: |\n          echo a\n          fi\n"), 8, "`fi` can only be used to end an `if`"),
        ("for without done", job("macos-latest", "run: |\n          for i in 1 2; do\n            echo $i\n"), 7, "`for` statement must end with `done`"),
        ("unclosed subshell", job("ubuntu-latest", "run: echo $(date\n"), 6, ""),
        ("explicit bash on windows (Git Bash)", job("windows-latest", "shell: bash\n        run: |\n          if true; then\n"), 8, "`then` must be followed"),
        ("explicit sh", job("ubuntu-latest", "shell: sh\n        run: |\n          fi\n"), 8, "can only be used"),
        ("custom template of bash", job("ubuntu-latest", "shell: bash -el {0}\n        run: |\n          fi\n"), 8, "can only be used"),
        ("default shell of a workflow on a matrix runner", "on: push\ndefaults:\n  run:\n    shell: bash\njobs:\n  j:\n    runs-on: ${{ matrix.os }}\n    steps:\n      - run: |\n          fi\n".to_string(), 10, "can only be used"),
        ("after an expression in the script", job("ubuntu-latest", "run: |\n          echo ${{ github.sha }}\n          if [ -z \"${{ github.ref }}\" ]; then\n            echo a\n"), 8, "must end with `fi`"),
        ("after a multi-line expression", job("ubuntu-latest", "run: |\n          echo ${{ format('{0}',\n             github.sha) }}\n          done\n"), 9, "can only be used"),
    ];
    for (what, src, line, want) in tests {
        let errs = lint(&src);
        assert_eq!(errs.len(), 1, "{what}: {errs:?}\n{src}");
        assert!(errs[0].message.contains(want), "{what}: {:?} should contain {want:?}", errs[0].message);
        assert_eq!(errs[0].line, line, "{what}: {:?}", errs[0]);
    }
}

#[test]
fn message_and_position() {
    let errs = lint(&job("ubuntu-latest", "run: |\n          echo hi\n          echo \"oops\n"));
    assert_eq!(errs.len(), 1, "{errs:?}");
    let e = &errs[0];
    assert_eq!((e.line, e.column, e.id.as_str()), (8, 16, "shell-syntax"));
    assert_eq!(
        e.message,
        "syntax error in the bash script of this step (line 2 of the script): reached EOF without closing quote `\"`. found by the built-in parser because shellcheck did not run"
    );
}

/// The line of the finding is the one of the script as written, also after an expression that spans lines.
#[test]
fn line_after_multiline_expression() {
    let src = job(
        "ubuntu-latest",
        "run: |\n          echo ${{ format('{0}',\n            github.sha) }}\n          echo ok\n          done\n",
    );
    let errs = lint(&src);
    assert_eq!(errs.len(), 1, "{errs:?}");
    assert!(errs[0].message.contains("(line 4 of the script)") && errs[0].line == 10, "{:?}", errs[0]);
}

#[test]
fn not_reported() {
    let tests = [
        (
            "heredoc with an expression",
            job(
                "ubuntu-latest",
                "run: |\n          cat <<EOF > out.txt\n          sha ${{ github.sha }}\n          it's \"quoted\n          EOF\n",
            ),
        ),
        (
            "quoted heredoc",
            job("ubuntu-latest", "run: |\n          cat <<'EOF'\n          $(not run `at all\n          EOF\n"),
        ),
        (
            "indented heredoc",
            job(
                "ubuntu-latest",
                "run: |\n          if true; then\n            cat <<-EOF\n          \tindented\n          \tEOF\n          fi\n",
            ),
        ),
        (
            "double bracket",
            job(
                "ubuntu-latest",
                "run: |\n          if [[ \"$A\" == b* && -n $C ]]; then echo ok; fi\n          [[ $x =~ ^(a|b)+$ ]] || true\n",
            ),
        ),
        (
            "process substitution",
            job("ubuntu-latest", "run: |\n          diff <(sort a) <(sort b)\n          tee >(cat) < /dev/null\n"),
        ),
        (
            "arrays and associative arrays in bash",
            job(
                "ubuntu-latest",
                "run: |\n          arr=(a b c)\n          declare -A map=([k]=v)\n          echo \"${arr[@]}\" \"${#arr[@]}\" \"${map[k]}\"\n",
            ),
        ),
        (
            "here-string",
            job("ubuntu-latest", "run: |\n          read -r a b <<< \"x y\"\n          grep -q x <<<\"$a\"\n"),
        ),
        (
            "case with fallthrough",
            job(
                "ubuntu-latest",
                "run: |\n          case \"$X\" in\n            a) echo a ;;&\n            b) echo b ;&\n            *) echo other ;;\n          esac\n",
            ),
        ),
        (
            "expressions as words",
            job(
                "ubuntu-latest",
                "run: |\n          if ${{ contains(github.ref, 'x') }}; then\n            echo \"${{ matrix.os }}\" > ${{ env.OUT }}\n          fi\n          for f in ${{ inputs.files }}; do echo $f; done\n",
            ),
        ),
        (
            "expression with quotes and braces",
            job("ubuntu-latest", "run: echo '${{ toJSON(github.event) }}' \"${{ format('{0}}', 'a') }}\"\n"),
        ),
        (
            "}} inside a string literal of an expression",
            job(
                "ubuntu-latest",
                "run: |\n          if ${{ contains(github.event.head_commit.message, '}}') }}; then echo \"${{ format('{0}}', 'a') }}\"; fi\n",
            ),
        ),
        (
            "escaped quote and braces in an expression",
            job("ubuntu-latest", "run: echo \"${{ format('it''s }} {{0}}', github.sha) }}\" '${{ '}}' }}'\n"),
        ),
        ("nested braces in format()", job("ubuntu-latest", "run: echo \"${{ format('{{{0}}}', github.sha) }}\"\n")),
        (
            "expression with an unterminated string literal is not read",
            job("ubuntu-latest", "run: |\n          echo ${{ 'abc }}\n          fi\n"),
        ),
        (
            "expression that does not parse is not read",
            job("ubuntu-latest", "run: |\n          echo ${{ 1 + }}\n          fi\n"),
        ),
        ("expression inside arithmetic", job("ubuntu-latest", "run: echo $(( ${{ github.run_number }} + 1 ))\n")),
        (
            "arrays in sh (only valid in bash, and a bash on some runners)",
            job("ubuntu-latest", "shell: sh\n        run: |\n          arr=(1 2)\n          [[ -n $arr ]]\n"),
        ),
        ("pwsh script", job("ubuntu-latest", "shell: pwsh\n        run: |\n          if ($true) { Write-Host \"x\n")),
        ("powershell script", job("windows-latest", "shell: powershell\n        run: |\n          fi \"\n")),
        ("cmd script", job("windows-latest", "shell: cmd\n        run: |\n          echo \"unclosed\n")),
        ("python script", job("ubuntu-latest", "shell: python\n        run: |\n          print(\"a\"\n")),
        ("custom shell", job("ubuntu-latest", "shell: perl {0}\n        run: |\n          print \"unclosed;\n")),
        ("dynamic shell", job("ubuntu-latest", "shell: ${{ matrix.shell }}\n        run: |\n          fi\n")),
        (
            "default shell of a Windows runner is pwsh",
            job("windows-latest", "run: |\n          if ($x) { Write-Host \"a\" }\n          fi \"\n"),
        ),
        ("default shell of a runner chosen by an expression", job("${{ matrix.os }}", "run: |\n          fi\n")),
        ("default shell of a matrix with Windows", job("[ubuntu-latest, windows-latest]", "run: |\n          fi\n")),
        ("default shell of a runner of unknown system", job("self-hosted", "run: |\n          fi\n")),
        ("carriage return", job("ubuntu-latest", "run: \"echo a\\r\\nif true; then\\r\\n\"\n")),
        (
            "unclosed expression is not read",
            job("ubuntu-latest", "run: |\n          echo ${{ github.sha\n          fi\n"),
        ),
        ("step that uses an action", job("ubuntu-latest", "uses: actions/checkout@v4\n")),
        ("empty script", job("ubuntu-latest", "run: \"\"\n")),
        (
            "valid script",
            job(
                "ubuntu-latest",
                "run: |\n          set -euo pipefail\n          f() { echo \"$1\"; }\n          f a | while read -r l; do echo \"$l\"; done\n",
            ),
        ),
    ];
    for (what, src) in tests {
        let errs = lint(&src);
        assert!(errs.is_empty(), "{what}: {errs:?}\n{src}");
    }
}

fn factory_rules(cfg: Option<Config>) -> usize {
    let mut env = RuleEnv::new("test.yaml", b"", ".");
    env.config = cfg.map(Arc::new);
    // The factory of shellcheck runs first and could not create its rule
    env.skipped.insert("shellcheck".to_string());
    (FACTORY.new)(&mut env).len()
}

#[test]
fn is_off_in_the_correctness_profile() {
    let profile = |p| {
        let mut c = Config::default();
        c.profile = Some(p);
        c
    };
    assert_eq!(
        factory_rules(Some(profile(Profile::Correctness))),
        0,
        "the rule is not part of the correctness profile"
    );
    assert_eq!(factory_rules(Some(profile(Profile::Default))), 1, "the rule is part of the default profile");
    assert_eq!(factory_rules(None), 1);
}

/// Whether the rules for the file have shell-syntax, with the command of shellcheck and the configuration.
fn has_shell_syntax(shellcheck: &str, cfg: Option<Config>) -> bool {
    let mut env = RuleEnv::new("test.yaml", b"", ".");
    env.external.shellcheck = shellcheck.to_string();
    env.config = cfg.map(Arc::new);
    let rules = new_builtin_rules(&mut env);
    rules.iter().any(|(f, _)| f.name == "shell-syntax")
}

#[test]
fn runs_without_shellcheck() {
    assert!(has_shell_syntax("", None), "turned off with an empty command");
    assert!(has_shell_syntax("/nonexistent/dir/shellcheck", None), "command not found");
}

/// shellcheck reports its SC1xxx syntax errors itself, so the built-in parser stays silent when it runs.
#[cfg(unix)]
#[test]
fn is_silent_when_shellcheck_runs() {
    let Ok(sh) = crate::external::look_path("sh") else { return };
    assert!(!has_shell_syntax(&sh, None), "shellcheck ran, so there must be no second finding");
    // The shellcheck rule is off in the configuration: its findings would be dropped
    let mut c = Config::default();
    c.rules
        .insert("shellcheck".to_string(), jactionlint_config::RuleConfig::with_level(jactionlint_core::Severity::Off));
    assert!(has_shell_syntax(&sh, Some(c)));
}

#[test]
fn composite_action() {
    let src = "name: a\ndescription: d\nruns:\n  using: composite\n  steps:\n    - shell: bash\n      run: |\n        if true; then\n    - shell: pwsh\n      run: |\n        if ($true) { \"x\n";
    let (w, errs) = jactionlint_workflow::parse_action(src);
    assert!(errs.is_empty(), "{errs:?}");
    let errs = run(&w.unwrap());
    assert_eq!(errs.len(), 1, "{errs:?}");
    assert_eq!(errs[0].line, 8, "{:?}", errs[0]);
}

#[test]
fn sanitize() {
    let s = |v: &str| Str { value: v.to_string(), ..Default::default() };
    assert_eq!(sanitize_script_expressions(&s("a ${{ x }} b")).as_deref(), Some("a ________ b"));
    assert_eq!(sanitize_script_expressions(&s("a ${{ '}}' }} b")).as_deref(), Some("a ___________ b"));
    assert_eq!(sanitize_script_expressions(&s("a ${{ x")), None);
    assert_eq!(sanitize_script_expressions(&s("plain")).as_deref(), Some("plain"));
}
