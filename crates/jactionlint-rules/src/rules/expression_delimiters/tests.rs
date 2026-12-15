//! The tests of rule_expression_delimiters_test.go.

use std::sync::Arc;

use jactionlint_config::Config;
use jactionlint_core::Error;

use super::*;
use crate::pass::Visitor;
use crate::rule::RuleEnv;
use crate::rules::triggers_test::{apply, config, lines, lint, rule_config};

fn cfg() -> Config {
    rule_config(&[ID])
}

fn pedantic() -> Config {
    config(&format!("profile: correctness\nrules:\n  {ID}:\n    level: error\n    pedantic: true\n"))
}

fn step(rest: &str) -> String {
    format!("on: push\njobs:\n  a:\n    runs-on: ubuntu-latest\n    steps:\n      - {rest}")
}

#[test]
fn expression_delimiters() {
    let tests: Vec<(&str, String, Vec<usize>)> = vec![
        // reported
        (
            "single brace in env",
            "on: push\nenv:\n  REF: ${ github.ref }\njobs:\n  a:\n    runs-on: ubuntu-latest\n    steps:\n      - run: echo\n"
                .into(),
            vec![3],
        ),
        (
            "single brace in with",
            step("uses: actions/setup-node@v4\n        with:\n          node-version: ${ matrix.node }\n"),
            vec![8],
        ),
        (
            "single brace with spaces inside",
            step("uses: actions/setup-node@v4\n        with:\n          node-version: ${matrix.node}\n"),
            vec![8],
        ),
        ("single brace in a condition", step("run: echo\n        if: ${ github.ref == 'refs/heads/main' }\n"), vec![7]),
        ("single brace in a name", step("name: Deploy ${ github.sha }\n        run: echo\n"), vec![6]),
        (
            "single brace in a job output",
            "on: push\njobs:\n  a:\n    runs-on: ubuntu-latest\n    outputs:\n      v: ${ steps.x.outputs.v }\n    steps:\n      - run: echo\n".into(),
            vec![6],
        ),
        (
            "single brace in a function call",
            step("run: echo\n        env:\n          A: ${ format('{0}-x', github.sha) }\n"),
            vec![8],
        ),
        ("two in a value", step("run: echo\n        env:\n          A: ${ github.sha }-${ github.ref }\n"), vec![8, 8]),
        ("space after the dollar", step("run: echo\n        env:\n          T: $ {{ github.sha }}\n"), vec![8]),
        ("space between the braces", step("run: echo\n        env:\n          T: ${ { github.sha }}\n"), vec![8]),
        ("no dollar", step("run: echo\n        env:\n          T: \"{{ github.sha }}\"\n"), vec![8]),
        ("no dollar inside text", step("run: echo\n        env:\n          T: image-{{ github.sha }}-x\n"), vec![8]),
        (
            "no dollar with a function",
            step("run: echo\n        env:\n          T: image-{{ format('{0}', github.sha) }}\n"),
            vec![8],
        ),
        ("in a multi-line plain value", step("uses: a/b@v1\n        with:\n          x: one\n            two ${ github.sha }\n"), vec![9]),
        (
            "reusable workflow input",
            "on: push\njobs:\n  a:\n    uses: ./.github/workflows/w.yaml\n    with:\n      x: ${ github.sha }\n".into(),
            vec![6],
        ),
        // not reported
        ("a normal expression", step("run: echo\n        env:\n          A: ${{ github.sha }}\n"), vec![]),
        ("a normal expression next to braces", step("run: echo\n        env:\n          A: \"{${{ github.sha }}}\"\n"), vec![]),
        ("shell variable in env", step("run: echo\n        env:\n          A: ${HOME}/x ${PATH}\n"), vec![]),
        ("shell syntax in run", step("run: echo ${ github.sha } ${HOME} {{ github.sha }} $ {{ x }}\n"), vec![]),
        ("shell syntax in a block of run", step("run: |\n          echo \"${github.sha}\"\n          echo {{ github.sha }}\n"), vec![]),
        (
            "go template",
            step("run: echo\n        env:\n          A: \"{{ .Id }} {{ .Values.x }} {{ range .Items }}\"\n"),
            vec![],
        ),
        ("helm values", step("run: echo\n        env:\n          A: \"{{ Values.x }}\"\n"), vec![]),
        ("unknown name", step("run: echo\n        env:\n          A: ${ foo.bar } ${ github }\n"), vec![]),
        (
            "an expression in a string of an expression",
            step("run: echo\n        env:\n          A: ${{ format('{{ github.sha }}', 1) }}\n"),
            vec![],
        ),
        (
            "script of github-script",
            step("uses: actions/github-script@v7\n        with:\n          script: |\n            const x = `${ github.sha } {{ github.sha }}`\n"),
            vec![],
        ),
        ("camelCase code input", step("uses: a/b@v1\n        with:\n          afterBuild: echo ${ github.sha }\n"), vec![]),
        ("camelCase input that is not code", step("uses: a/b@v1\n        with:\n          runId: ${ github.run_id }\n"), vec![8]),
        ("command input", step("uses: a/b@v1\n        with:\n          run-command: echo ${ github.sha }\n"), vec![]),
        ("three braces", step("run: echo\n        env:\n          A: \"{{{ github.sha }}}\"\n"), vec![]),
        ("without closing braces", step("run: echo\n        env:\n          A: \"{{ github.sha\"\n"), vec![]),
        ("run-id is not code", step("uses: a/b@v1\n        with:\n          run-id: ${ github.run_id }\n"), vec![8]),
    ];
    for (what, src, want) in tests {
        assert_eq!(lines(&lint(&[&FACTORY], Some(cfg()), &src), ID), want, "{what}");
    }
}

#[test]
fn expression_delimiters_pedantic() {
    let step = |rest: &str| {
        format!(
            "on: push\njobs:\n  a:\n    runs-on: ubuntu-latest\n    steps:\n      - uses: a/b@v1\n        with:\n{rest}"
        )
    };
    let tests: Vec<(&str, String, Vec<usize>)> = vec![
        ("variable", step("          path: $HOME/x\n"), vec![8]),
        ("braces", step("          path: ${HOME}/x\n"), vec![8]),
        ("workspace", step("          path: $GITHUB_WORKSPACE/x\n"), vec![8]),
        (
            "token",
            step("          path: $GITHUB_TOKEN ${GITHUB_EVENT_PATH} $GITHUB_ACTION_REPOSITORY $GITHUB_RETENTION_DAYS $RUNNER_DEBUG $RUNNER_ENVIRONMENT\n"),
            vec![8, 8, 8, 8, 8, 8],
        ),
        ("two", step("          path: $A:${B}\n"), vec![8, 8]),
        ("escaped dollar", step("          path: $$HOME \\$HOME\n"), vec![]),
        ("a number or a special variable", step("          path: $1 $? $(pwd) ${HOME:-x} $\n"), vec![]),
        ("expression", step("          path: ${{ env.HOME }}/x\n"), vec![]),
        ("input that holds code", step("          script: echo $HOME\n          args: $HOME\n          pre-run: $HOME\n"), vec![]),
        (
            "env of a step is not checked",
            "on: push\njobs:\n  a:\n    runs-on: ubuntu-latest\n    steps:\n      - run: echo\n        env:\n          P: $HOME\n"
                .into(),
            vec![],
        ),
    ];
    for (what, src, want) in tests {
        assert_eq!(lines(&lint(&[&FACTORY], Some(cfg()), &src), ID), Vec::<usize>::new(), "{what}");
        assert_eq!(lines(&lint(&[&FACTORY], Some(pedantic()), &src), ID), want, "{what} (pedantic)");
    }
}

// TestExpressionDelimitersFix. v2 lints the fixed file again (`fixAndLint`); the findings of the rule are checked to be
// gone the same way.
#[test]
fn expression_delimiters_fix() {
    const HEAD: &str =
        "on: push\njobs:\n  a:\n    runs-on: ubuntu-latest\n    steps:\n      - run: echo\n        env:\n";
    let tests = [
        ("single brace", "          A: ${ github.ref }\n", "          A: ${{ github.ref }}\n"),
        ("single brace without spaces", "          A: x-${github.sha}-y\n", "          A: x-${{github.sha}}-y\n"),
        (
            "function",
            "          A: ${ format('{0}}', github.sha) }\n",
            "          A: ${{ format('{0}}', github.sha) }}\n",
        ),
        ("double quoted", "          A: \"v-${ github.sha }\"\n", "          A: \"v-${{ github.sha }}\"\n"),
        ("single quoted", "          A: 'v-${ github.sha }'\n", "          A: 'v-${{ github.sha }}'\n"),
        ("space after the dollar", "          A: $ {{ github.sha }}\n", "          A: ${{ github.sha }}\n"),
        ("spaces after the dollar", "          A: $  {{ github.sha }}\n", "          A: ${{ github.sha }}\n"),
        ("space between the braces", "          A: ${ { github.sha }}\n", "          A: ${{ github.sha }}\n"),
        ("no dollar", "          A: x-{{ github.sha }}\n", "          A: x-${{ github.sha }}\n"),
        ("no dollar quoted", "          A: \"{{ github.sha }}\"\n", "          A: \"${{ github.sha }}\"\n"),
        (
            "escape in the text",
            "          A: \"\\u0041 ${ github.sha }\"\n",
            "          A: \"\\u0041 ${{ github.sha }}\"\n",
        ),
        ("folded lines in the expression", "          A: x ${ github.sha ==\n            'a' }\n", ""),
        ("invalid expression", "          A: ${ github.sha ==}\n", ""),
    ];
    for (what, env, want) in tests {
        let src = format!("{HEAD}{env}");
        let errs = lint(&[&FACTORY], Some(cfg()), &src);
        assert!(!errs.is_empty(), "{what}");
        if want.is_empty() {
            assert!(errs.iter().all(|e| e.fix.is_none()), "{what}: {errs:?}");
            continue;
        }
        assert!(errs.iter().all(|e| e.fix.as_ref().is_some_and(|f| !f.unsafe_)), "{what}");
        let out = apply(&src, &errs);
        assert_eq!(out, format!("{HEAD}{want}"), "{what}");
        assert_eq!(lines(&lint(&[&FACTORY], Some(cfg()), &out), ID), Vec::<usize>::new(), "{what}: left");
    }
}

#[test]
fn expression_delimiters_no_fix_reasons() {
    let src = "on: push\njobs:\n  a:\n    runs-on: ubuntu-latest\n    steps:\n      - run: echo\n        env:\n          A: ${ github.sha ==}\n          B: x ${ github.sha ==\n            'a' }\n";
    let errs = lint(&[&FACTORY], Some(cfg()), src);
    assert_eq!(errs.len(), 2, "{errs:?}");
    for e in &errs {
        assert!(e.fix.is_none());
        let n = e.no_fix.as_ref().unwrap();
        assert_eq!(n.code, NoFixCode::UnsupportedShape);
        assert!(!n.reason.is_empty());
    }
}

#[test]
fn expression_delimiters_position_with_non_ascii() {
    let src = "on: push\njobs:\n  a:\n    runs-on: ubuntu-latest\n    steps:\n      - run: echo\n        env:\n          A: \"é-é ${ github.sha }\"\n";
    let errs = lint(&[&FACTORY], Some(cfg()), src);
    assert_eq!(errs.len(), 1, "{errs:?}");
    assert_eq!((errs[0].line, errs[0].column), (8, 19));
    assert_eq!(
        errs[0].message,
        "\"${ github.sha }\" is not an expression: GitHub expands only `${{ }}` with two braces, so this text reaches the workflow as it is. write `${{ github.sha }}`"
    );
    assert_eq!((errs[0].end_line, errs[0].end_column), (8, 34));
}

/// The rule on an action.yml.
fn lint_action(cfg: Config, src: &str) -> Vec<Error> {
    let (Some(w), errs) = jactionlint_workflow::parse_action(src) else { panic!("{src}") };
    assert!(errs.is_empty(), "{errs:?}");
    let mut env = RuleEnv::new("action.yml", src.as_bytes(), ".");
    env.action = true;
    let mut rules = (FACTORY.new)(&mut env);
    let cfg = Arc::new(cfg);
    for r in rules.iter_mut() {
        r.base_mut().set_config(cfg.clone());
    }
    {
        let mut v = Visitor::new();
        for r in rules.iter_mut() {
            v.add_pass(r.as_mut());
        }
        v.visit(&w).unwrap();
    }
    rules.iter_mut().flat_map(|r| r.base_mut().take_errs()).collect()
}

#[test]
fn expression_delimiters_runner_variable_advice() {
    let tests = [
        ("GITHUB_TOKEN", "`${{ github.token }}`"),
        ("GITHUB_EVENT_PATH", "`${{ github.event_path }}`"),
        ("GITHUB_ACTION_REPOSITORY", "`${{ github.action_repository }}`"),
        ("GITHUB_RETENTION_DAYS", "`${{ github.retention_days }}`"),
        ("RUNNER_DEBUG", "`${{ runner.debug }}`"),
        ("RUNNER_ENVIRONMENT", "`${{ runner.environment }}`"),
        // github.action_path exists only in a composite action
        ("GITHUB_ACTION_PATH", "no context has it"),
    ];
    for (name, want) in tests {
        let src = format!(
            "on: push\njobs:\n  a:\n    runs-on: ubuntu-latest\n    steps:\n      - uses: a/b@v1\n        with:\n          x: ${name}\n"
        );
        let errs = lint(&[&FACTORY], Some(pedantic()), &src);
        assert!(errs.len() == 1 && errs[0].message.contains(want), "{name}: {errs:?}");
    }
    let src = "name: x\ndescription: y\nruns:\n  using: composite\n  steps:\n    - uses: a/b@v1\n      with:\n        x: $GITHUB_ACTION_PATH\n";
    let errs = lint_action(pedantic(), src);
    assert!(errs.len() == 1 && errs[0].message.contains("`${{ github.action_path }}`"), "{errs:?}");
}

#[test]
fn input_holds_code_cases() {
    for (name, want) in [
        ("script", true),
        ("afterBuild", true),
        ("pre-run", true),
        ("run", true),
        ("run-id", false),
        ("runId", false),
        ("node-version", false),
        ("run-command", true),
    ] {
        assert_eq!(input_holds_code(name), want, "{name}");
    }
}
