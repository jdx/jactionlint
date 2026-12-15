//! The tests of template_injection_test.go, template_injection_event_text_test.go, shell_scan_test.go and of the
//! helpers of agent_actions_test.go.
//!
//! The rule runs alone here. The findings of the ID template-injection of a property which the table of untrusted
//! inputs knows directly (`github.event.issue.title`, `github.head_ref`, ...) come from the check of the expression
//! rule in v2, so the wanted findings of the Go tests are listed without them (`sema` in the tables says how many
//! there are). The tests of the fixes (TestTemplateInjectionFixes and the other `Fix` tests) lint whole files and are in
//! `crates/jactionlint/tests/expression.rs`.

use jactionlint_config::Config;
use jactionlint_core::Error;

use super::agent_actions::{
    AGENT_ACTIONS, agent_action_names, json, risky_tool_rule, shell_words, split_tool_list, strip_loose_json,
};
use super::context::posix_shell_template;
use super::new_rule;
use super::shell_scan::{ShPlace, ShQuote, ShSpan, analyze_shell_placeholders};
use super::sinks::{CODE_EXEC_TABLE, is_code_exec_input};
use crate::rule::{ActionScope, RuleFactory};
use crate::rules::triggers_test::{config, lint};

/// The rule as the factory "expression" makes it.
static TI: RuleFactory = RuleFactory {
    name: "expression",
    ids: &["template-injection"],
    action: ActionScope::Applies,
    action_except: &[],
    new: |env| vec![new_rule(env)],
};

/// `tiConfig`.
fn ti_config() -> Config {
    config(
        "profile: pedantic\nrules:\n  concurrency-limits: off\n  missing-permissions: off\n  missing-timeout: off\n  anonymous-definition: off\n  require-shell: off\n  require-expression-wrapping: off\n  unpinned-uses: off\n  undefined-property:\n    strict-event-payloads: false\n",
    )
}

fn ti_workflow(runs: &str) -> String {
    format!("on: pull_request_target\njobs:\n  j:\n    runs-on: ubuntu-latest\n    steps:\n{runs}")
}

/// `findingName`.
fn finding_name(e: &Error) -> &str {
    if e.retired_id.is_empty() { &e.id } else { &e.retired_id }
}

fn names(errs: &[Error]) -> Vec<String> {
    errs.iter().filter(|e| e.id.starts_with("template-injection")).map(|e| finding_name(e).to_string()).collect()
}

#[test]
fn template_injection_tiers() {
    // (name, step, want of v2, findings of the check of the expression rule among them)
    let tests: &[(&str, &str, &[&str], usize)] = &[
        ("direct", "      - run: echo '${{ github.event.issue.title }}'\n", &["template-injection"], 1),
        ("dispatch input named id", "      - run: echo '${{ github.event.inputs.id }}'\n", &["template-injection"], 0),
        (
            "dispatch input named sha",
            "      - run: echo '${{ github.event.inputs.sha }}'\n",
            &["template-injection"],
            0,
        ),
        (
            "dispatch input named number",
            "      - run: echo '${{ github.event.inputs.number }}'\n",
            &["template-injection"],
            0,
        ),
        (
            "client payload named sha",
            "      - run: echo '${{ github.event.client_payload.sha }}'\n",
            &["template-injection"],
            0,
        ),
        ("event id", "      - run: echo '${{ github.event.pull_request.id }}'\n", &["template-injection-trusted"], 0),
        (
            "bracket access of the context",
            "      - run: echo '${{ github['event'].issue.title }}'\n",
            &["template-injection"],
            1,
        ),
        (
            "bracket access all the way",
            "      - run: echo \"${{ github['event']['issue']['Title'] }}\"\n",
            &["template-injection"],
            1,
        ),
        ("mixed-case property", "      - run: echo '${{ github.event.issue.Title }}'\n", &["template-injection"], 1),
        ("mixed-case index", "      - run: echo \"${{ github.event.issue['Title'] }}\"\n", &["template-injection"], 1),
        ("index", "      - run: echo \"${{ github.event.issue['title'] }}\"\n", &["template-injection"], 1),
        (
            "index with a number",
            "      - run: echo \"${{ github.event.commits[0].message }}\"\n",
            &["template-injection"],
            1,
        ),
        (
            "index with a number and a mixed-case property",
            "      - run: echo \"${{ github.event.commits[0].Message }}\"\n",
            &["template-injection"],
            1,
        ),
        (
            "index with an expression",
            "      - run: echo \"${{ github.event.commits[strategy.job-index].message }}\"\n",
            &["template-injection"],
            1,
        ),
        (
            "index with an expression and a mixed-case property",
            "      - run: echo \"${{ github.event.commits[strategy.job-index].Message }}\"\n",
            &["template-injection"],
            1,
        ),
        (
            "index with a matrix value",
            "      - run: echo \"${{ github.event.commits[matrix.i].Author.Email }}\"\n",
            &["template-injection"],
            1,
        ),
        ("filter", "      - run: echo \"${{ github.event.commits.*.message }}\"\n", &["template-injection"], 1),
        (
            "filter with a mixed-case property",
            "      - run: echo \"${{ github.event.commits.*.Message }}\"\n",
            &["template-injection"],
            1,
        ),
        (
            "mixed-case context and properties",
            "      - run: echo \"${{ GitHub.Event.Pull_Request.Head.REF }}\"\n",
            &["template-injection"],
            1,
        ),
        (
            "mixed-case bracket after an index",
            "      - run: echo \"${{ github.event.commits[0]['Message'] }}\"\n",
            &["template-injection"],
            1,
        ),
        (
            "every untrusted expression of a script",
            "      - run: |\n          echo '${{ github.head_ref }}'\n          echo '${{ github.event.issue.body }}'\n",
            &["template-injection", "template-injection"],
            2,
        ),
        (
            "github-script",
            "      - uses: actions/github-script@v7\n        with:\n          script: console.log('${{ github.head_ref }}')\n",
            &["template-injection"],
            1,
        ),
        (
            "code input of another action",
            "      - uses: nick-fields/retry@v3\n        with:\n          command: echo ${{ github.head_ref }}\n",
            &["template-injection"],
            1,
        ),
        (
            "plain input of an action",
            "      - uses: actions/stale@v9\n        with:\n          stale-pr-message: ${{ github.head_ref }}\n",
            &[],
            0,
        ),
        (
            "object holding untrusted properties",
            "      - run: echo '${{ toJSON(github.event) }}'\n",
            &["template-injection"],
            0,
        ),
        (
            "env set from untrusted",
            "      - run: echo '${{ env.TITLE }}'\n        env:\n          TITLE: ${{ github.event.issue.title }}\n",
            &["template-injection"],
            0,
        ),
        ("undefined env variable", "      - run: echo '${{ env.TITLE }}'\n", &["template-injection-expansion"], 0),
        (
            "safe functions",
            "      - run: echo '${{ contains(github.event.issue.title, 'x') }}'\n",
            &["template-injection-trusted"],
            0,
        ),
        (
            "shell variable",
            "      - run: echo \"$TITLE\"\n        env:\n          TITLE: ${{ github.event.issue.title }}\n",
            &[],
            0,
        ),
        ("free text input", "      - run: echo '${{ inputs.name }}'\n", &["template-injection"], 0),
        (
            "step output",
            "      - id: s\n        run: echo x\n      - run: echo '${{ steps.s.outputs.v }}'\n",
            &["template-injection-expansion"],
            0,
        ),
        ("branch name", "      - run: echo '${{ github.ref_name }}'\n", &["template-injection"], 0),
        (
            "trusted",
            "      - run: echo '${{ github.repository }} ${{ runner.os }} ${{ secrets.TOKEN }}'\n",
            &["template-injection-trusted", "template-injection-trusted", "template-injection-trusted"],
            0,
        ),
        (
            "tested only",
            "      - run: echo '${{ github.event_name == 'push' && 'a' || 'b' }}'\n",
            &["template-injection-trusted"],
            0,
        ),
        (
            "and keeps only its right operand",
            "      - run: echo '${{ inputs.x && 'a' || 'b' }}'\n",
            &["template-injection-trusted"],
            0,
        ),
        ("or can return its left operand", "      - run: echo '${{ inputs.x || 'b' }}'\n", &["template-injection"], 0),
        ("mixed case branch name", "      - run: echo '${{ GitHub.Ref_Name }}'\n", &["template-injection"], 0),
        ("mixed case input", "      - run: echo '${{ Inputs.NAME }}'\n", &["template-injection"], 0),
        ("unknown context", "      - run: echo '${{ unknown.x }}'\n", &[], 0),
        ("not a script", "      - name: ${{ github.event.issue.title }}\n        run: echo\n", &[], 0),
    ];
    for (name, step, want, sema) in tests {
        let got = names(&lint(&[&TI], Some(ti_config()), &ti_workflow(step)));
        // the findings of the expression rule are of the ID template-injection: they are the first ones of `want`
        // in every case which has them
        let want: Vec<&str> = want[*sema..].to_vec();
        assert_eq!(got, want, "{name}");
    }
}

#[test]
fn template_injection_trusted_values() {
    let src = r#"on:
  workflow_dispatch:
    inputs:
      flag:
        type: boolean
      pick:
        type: choice
        options: [a, b]
      text:
        type: string
      loose:
jobs:
  j:
    runs-on: ubuntu-latest
    strategy:
      matrix:
        os: [a, b]
        dyn: ${{ fromJSON('[1]') }}
        include:
          - os: c
            extra: d
    env:
      LITERAL: value
      DYNAMIC: ${{ github.sha }}
    steps:
      - run: echo '${{ inputs.flag }} ${{ inputs.pick }} ${{ github.event.inputs.flag }}'
      - run: echo '${{ inputs.text }} ${{ inputs.loose }} ${{ inputs.undeclared }}'
      - run: echo '${{ matrix.os }} ${{ matrix.extra }}'
      - run: echo '${{ matrix.dyn }}'
      - run: echo '${{ env.LITERAL }}'
      - run: echo '${{ env.DYNAMIC }}'
      - run: echo '${{ needs.x.result }} ${{ steps.x.outcome }}'
"#;
    let errs = lint(&[&TI], Some(ti_config()), src);
    let got: Vec<String> = errs
        .iter()
        .filter(|e| e.id.starts_with("template-injection"))
        .map(|e| format!("{} {}", finding_name(e), e.message.split('"').nth(1).unwrap()))
        .collect();
    let want = [
        "template-injection-trusted inputs.flag",
        "template-injection-trusted inputs.pick",
        "template-injection-trusted github.event.inputs.flag",
        "template-injection inputs.text",
        "template-injection inputs.loose",
        "template-injection inputs.undeclared",
        "template-injection-trusted matrix.os",
        "template-injection-trusted matrix.extra",
        "template-injection-expansion matrix.dyn",
        "template-injection-trusted env.LITERAL",
        "template-injection-expansion env.DYNAMIC",
        "template-injection-trusted needs.x.result",
        "template-injection-trusted steps.x.outcome",
    ];
    assert_eq!(got, want);
}

#[test]
fn posix_shell_template_of_shells() {
    for (shell, want) in [
        ("bash", true),
        ("sh", true),
        ("BASH", true),
        ("bash {0}", true),
        ("bash -eo pipefail {0}", true),
        ("bash --noprofile --norc -eo pipefail {0}", true),
        ("/bin/bash -e {0}", true),
        ("dash {0}", true),
        ("zsh {0}", true),
        ("", false),
        ("pwsh", false),
        ("pwsh -command \". '{0}'\"", false),
        ("python {0}", false),
        ("cmd /D /E:ON /V:OFF /S /C \"CALL \"{0}\"\"", false),
        ("bash -c '{0}'", false),
        ("bash {0} -e", false),
        ("bash $X {0}", false),
        ("bash; rm {0}", false),
        ("bash | cat {0}", false),
    ] {
        assert_eq!(posix_shell_template(shell), want, "{shell:?}");
    }
}

/// `TestTemplateInjectionInputsFollowTheProfile`.
#[test]
fn template_injection_inputs_follow_the_profile() {
    let src = "on:\n  workflow_dispatch:\n    inputs:\n      t:\n        type: string\njobs:\n  j:\n    runs-on: ubuntu-latest\n    steps:\n      - run: echo \"${{ inputs.t }} ${{ github.ref_name }}\"\n";
    let count = |cfg: &str| {
        lint(&[&TI], Some(config(cfg)), src).iter().filter(|e| e.id.starts_with("template-injection")).count()
    };
    assert_eq!(count("profile: correctness\n"), 0);
    assert_eq!(count("profile: default\n"), 2);
    assert_eq!(count("profile: correctness\nrules:\n  template-injection: error\n"), 2);
    assert_eq!(count("profile: default\nrules:\n  template-injection: off\n"), 0);
}

/// `TestTemplateInjectionSinksOff` (agent_actions_test.go).
#[test]
fn template_injection_sinks_off() {
    let src = "on: issue_comment\njobs:\n  a:\n    runs-on: ubuntu-latest\n    container:\n      image: x\n      options: ${{ github.event.comment.body }}\n    steps:\n      - run: echo\n";
    let n = |cfg: Config| lint(&[&TI], Some(cfg), src).iter().filter(|e| e.id == "template-injection").count();
    assert_eq!(n(crate::rules::triggers_test::rule_config(&["agentic-actions"])), 1);
    assert_eq!(n(config("rules:\n  template-injection: off\n")), 0);
}

#[test]
fn template_injection_event_text() {
    let cfg = |profile: &str| {
        config(&format!(
            "profile: {profile}\nrules:\n  concurrency-limits: off\n  missing-permissions: off\n  missing-timeout: off\n  dangerous-triggers: off\n  unpinned-uses: off\n"
        ))
    };
    let run = |on: &str, expr: &str| {
        format!("{on}jobs:\n  j:\n    runs-on: ubuntu-latest\n    steps:\n      - run: echo '${{{{ {expr} }}}}'\n")
    };
    let tests = [
        ("previous title", "on: issues\n", "github.event.changes.title.from", "default", 1),
        ("previous body", "on: pull_request_target\n", "github.event.changes.body.from", "default", 1),
        ("previous base", "on: pull_request_target\n", "github.event.changes.base.ref.from", "default", 1),
        ("a field no payload has", "on: pull_request_target\n", "github.event.changes.head.ref.from", "default", 0),
        ("mixed case", "on: issues\n", "GitHub.Event.Changes.Title.From", "default", 1),
        ("homepage", "on: pull_request_target\n", "github.event.pull_request.head.repo.homepage", "default", 1),
        (
            "homepage of the base repository",
            "on: pull_request_target\n",
            "github.event.pull_request.base.repo.homepage",
            "default",
            0,
        ),
        ("wiki page", "on: gollum\n", "github.event.pages[0].title", "default", 1),
        ("wiki page url", "on: gollum\n", "github.event.pages[0].html_url", "default", 0),
        ("merge queue message", "on: merge_group\n", "github.event.merge_group.head_commit.message", "default", 1),
        (
            "merge queue author name",
            "on: merge_group\n",
            "github.event.merge_group.head_commit.author.name",
            "default",
            1,
        ),
        (
            "merge queue author email",
            "on: merge_group\n",
            "github.event.merge_group.head_commit.author.email",
            "default",
            0,
        ),
        (
            "merge queue committer",
            "on: merge_group\n",
            "github.event.merge_group.head_commit.committer.name",
            "default",
            0,
        ),
        ("merge queue sha", "on: merge_group\n", "github.event.merge_group.head_sha", "default", 0),
        (
            "workflow run path",
            "on:\n  workflow_run:\n    workflows: [ci]\n",
            "github.event.workflow_run.path",
            "default",
            1,
        ),
        (
            "workflow path with another trigger first",
            "on: [push, workflow_run]\n",
            "github.event.workflow.path",
            "default",
            1,
        ),
        (
            "referenced workflows",
            "on:\n  workflow_run:\n    workflows: [ci]\n",
            "github.event.workflow_run.referenced_workflows[0].path",
            "default",
            1,
        ),
        ("workflow path of a dispatch", "on: workflow_dispatch\n", "github.event.workflow.path", "default", 0),
        (
            "workflow path of a dispatch is a pedantic finding",
            "on: workflow_dispatch\n",
            "github.event.workflow.path",
            "pedantic",
            1,
        ),
        ("workflow run path of a push", "on: push\n", "github.event.workflow_run.path", "default", 0),
        (
            "nothing of it under the correctness profile",
            "on: issues\n",
            "github.event.changes.title.from",
            "correctness",
            0,
        ),
    ];
    for (name, on, expr, profile, want) in tests {
        let got: Vec<String> = lint(&[&TI], Some(cfg(profile)), &run(on, expr))
            .into_iter()
            .filter(|e| e.id == "template-injection")
            .map(|e| e.message)
            .collect();
        assert_eq!(got.len(), want, "{name}: {got:?}");
        if profile != "pedantic" && want == 1 {
            assert!(got[0].contains("can hold shell syntax"), "{name}: {got:?}");
        }
    }

    // The correctness profile is what actionlint reports: the sinks do not know the new properties either
    let src = "on: pull_request_target\njobs:\n  j:\n    runs-on: ubuntu-latest\n    container:\n      image: node:20\n      options: --label ${{ github.event.changes.title.from }}\n    steps:\n      - run: echo\n      - uses: docker://alpine:3\n        env:\n          OLD: ${{ github.event.changes.title.from }}\n        with:\n          args: ${{ env.OLD }}\n";
    let errs = lint(&[&TI], Some(cfg("correctness")), src);
    assert!(errs.iter().all(|e| e.id != "template-injection"), "{errs:?}");

    // An environment variable set from such a property is followed into a sink, and an input is not an attacker's
    // text there
    let src = "on:\n  pull_request_target:\n  workflow_dispatch:\n    inputs:\n      x:\n        type: string\njobs:\n  j:\n    runs-on: ubuntu-latest\n    steps:\n      - uses: docker://alpine:3\n        env:\n          OLD: ${{ github.event.changes.title.from }}\n          IN: ${{ inputs.x }}\n        with:\n          args: ${{ env.OLD }}\n      - uses: docker://alpine:3\n        env:\n          IN: ${{ inputs.x }}\n        with:\n          args: ${{ env.IN }}\n";
    let got: Vec<Error> =
        lint(&[&TI], Some(cfg("default")), src).into_iter().filter(|e| e.id == "template-injection").collect();
    assert!(
        got.len() == 1
            && got[0].line == 16
            && got[0].message.contains(r#"holds the potentially untrusted input "github.event.changes.title.from""#),
        "{got:?}"
    );

    // sinks
    let src = "on: pull_request_target\njobs:\n  j:\n    runs-on: ubuntu-latest\n    container:\n      image: node:20\n      options: --label ${{ github.event.changes.title.from }}\n    steps:\n      - run: echo\n";
    let got: Vec<String> = lint(&[&TI], Some(cfg("default")), src)
        .into_iter()
        .filter(|e| e.id == "template-injection")
        .map(|e| e.message)
        .collect();
    assert!(got.len() == 1 && got[0].contains("the container of the job"), "{got:?}");
}

/// `TestAnalyzeShellPlaceholders`. Each "@" in the script stands for one placeholder.
#[test]
fn analyze_shell_placeholders_cases() {
    use ShQuote::{Double, Single, Unquoted};
    // (cannot, split, quote, unsafe)
    type W = (bool, bool, ShQuote, bool);
    const CANNOT: W = (true, false, Unquoted, false);
    const SPLIT: W = (true, true, Unquoted, false);
    const DOUBLE: W = (false, false, Double, false);
    const SINGLE: W = (false, false, Single, false);
    const ASSIGN: W = (false, false, Unquoted, true);
    let tests: &[(&str, &str, &[W])] = &[
        ("unquoted", "echo @", &[SPLIT]),
        ("double quoted", r#"echo "@""#, &[DOUBLE]),
        ("double quoted in text", r#"echo "a @ b""#, &[DOUBLE]),
        ("single quoted", "echo '@'", &[SINGLE]),
        ("single quote closed", "echo 'a' @", &[SPLIT]),
        ("single quote inside double quotes", r#"echo "it's @""#, &[DOUBLE]),
        ("double quote inside single quotes", r#"echo 'say "@"'"#, &[SINGLE]),
        ("escaped quote in double quotes", r#"echo "a\" @""#, &[DOUBLE]),
        ("backslash before placeholder", r"echo \@", &[CANNOT]),
        ("comment", "echo hi # @", &[CANNOT]),
        ("hash inside a word is not a comment", "echo a#b @", &[SPLIT]),
        ("comment ends at newline", "# c\necho \"@\"", &[DOUBLE]),
        ("command substitution", r#"echo "$(echo @)""#, &[CANNOT]),
        ("backticks", "echo `echo @`", &[CANNOT]),
        ("heredoc", "cat <<EOF\n@\nEOF", &[CANNOT]),
        ("here-string", "cat <<< \"@\"", &[CANNOT]),
        ("process substitution", "diff <(echo @) b", &[CANNOT]),
        ("ansi-c quote", "echo $'a' \"@\"", &[CANNOT]),
        ("case", "case \"@\" in a) ;; esac", &[CANNOT]),
        ("unterminated quote", r#"echo "@"#, &[CANNOT]),
        ("double brackets", r#"[[ "@" == a ]]"#, &[(false, false, Double, true)]),
        ("double brackets closed", r#"[[ a == b ]]; echo "@""#, &[DOUBLE]),
        ("two placeholders", r#"echo "@" '@' @"#, &[DOUBLE, SINGLE, SPLIT]),
        ("parameter expansion is fine", r#"echo "${A:-@}""#, &[DOUBLE]),
        ("for list", "for f in @; do echo \"$f\"; done", &[SPLIT]),
        ("for list after other words", "for f in a @ b; do :; done", &[SPLIT]),
        ("for list in a block", "if x; then\n  for f in @\n  do :; done\nfi", &[SPLIT]),
        ("for list quoted is fine", "for f in \"@\"; do :; done", &[DOUBLE]),
        ("for body is not the list", "for f in a b; do echo @; done", &[SPLIT]),
        ("select list", "select f in @; do break; done", &[CANNOT]),
        ("array assignment", "files=(a @)", &[SPLIT]),
        ("after an array assignment", "files=(a b); echo @", &[SPLIT]),
        ("for list after a braced variable", "for f in ${A} @; do :; done", &[SPLIT]),
        ("for list in a brace group", "{ for f in @; do :; done; }", &[SPLIT]),
        (
            "for list after a braced variable in a group",
            "{ for f in ${A}; do :; done; for g in ${B} @; do :; done; }",
            &[SPLIT],
        ),
        ("for list with a prefix assignment", "IFS=, for f in @; do :; done", &[SPLIT]),
        ("for list with a parameter expansion before", "for f in ${A:-x} @; do :; done", &[SPLIT]),
        ("for list word glued to a variable", "for f in ${A}@; do :; done", &[SPLIT]),
        ("for list over lines", "for f in a \\\n  @; do :; done", &[SPLIT]),
        ("for list on a pipeline line", "echo x | while read -r l; do for f in ${l} @; do :; done; done", &[SPLIT]),
        ("select list after a braced variable", "select f in ${A} @; do break; done", &[CANNOT]),
        ("array assignment after braced variable", "files=(${A} @)", &[SPLIT]),
        ("array assignment with declare", "declare -a files=(a @)", &[SPLIT]),
        ("array append", "files+=(@)", &[SPLIT]),
        ("array assignment over lines", "files=(\n  a\n  @\n)", &[SPLIT]),
        ("for body after braced list is fine", "for f in ${A}; do echo @; done", &[SPLIT]),
        ("assignment value", "A=@", &[ASSIGN]),
        ("assignment value after text", "A=pre@", &[ASSIGN]),
        ("assignment value after another assignment", "A=1 B=@ cmd", &[ASSIGN]),
        ("assignment value after an assignment with a placeholder", "A=@ B=@ cmd", &[ASSIGN, ASSIGN]),
        ("assignment value after a quoted assignment", "A=\"x\" B=@ cmd", &[ASSIGN]),
        ("argument after an assignment with a placeholder", "A=@ echo @", &[ASSIGN, SPLIT]),
        ("redirection target that looks like an assignment", "A=1 > FILE=@", &[SPLIT]),
        ("input redirection target that looks like an assignment", "cat < FILE=@", &[SPLIT]),
        ("assignment after a redirection target", "echo > out B=@", &[SPLIT]),
        ("assignment-looking argument after a braced variable", "echo ${A} B=@", &[SPLIT]),
        ("assignment after a brace group", "{ echo a; }; B=@", &[ASSIGN]),
        ("assignment-looking argument after an expansion with a semicolon", "echo ${A:-x;y} B=@", &[SPLIT]),
        ("assignment after a length expansion on the line before", "echo ${#A}\nB=@", &[ASSIGN]),
        ("assignment-looking argument of a command with a redirect", "echo > out B=@ x", &[SPLIT]),
        ("declaration is not an assignment", "export B=@", &[SPLIT]),
        ("assignment prefix of a command is not a single word argument", "A=1 echo @", &[SPLIT]),
        ("argument that looks like an assignment", "echo A=@", &[SPLIT]),
        ("export is not a plain assignment", "export A=@", &[SPLIT]),
        ("redirection target", "echo hi > @", &[SPLIT]),
        ("line continuation", "echo \\\n  \"@\"", &[DOUBLE]),
    ];
    for (name, script, want) in tests {
        let mut spans = Vec::new();
        let mut b = String::new();
        for c in script.chars() {
            if c == '@' {
                let start = b.len();
                b.push_str("${{ x }}");
                spans.push(ShSpan { start, end: b.len() });
            } else {
                b.push(c);
            }
        }
        let got: Vec<ShPlace> = analyze_shell_placeholders(&b, &spans);
        assert_eq!(got.len(), want.len(), "{name}");
        for (i, (g, w)) in got.iter().zip(want.iter()).enumerate() {
            assert_eq!(g.cannot, w.0, "{name}: place {i}: cannot");
            assert_eq!(!g.split.is_empty(), w.1, "{name}: place {i}: split");
            if w.0 {
                continue;
            }
            assert_eq!(g.quote, w.2, "{name}: place {i}: quote");
            assert_eq!(!g.unsafe_.is_empty(), w.3, "{name}: place {i}: unsafe");
        }
    }
}

/// The property of `FuzzAnalyzeShellPlaceholders` on its seeds: an unquoted placeholder is unsafe or unknown.
#[test]
fn analyze_shell_placeholders_seeds() {
    for script in
        [r#"echo "a" '${{ x }}' ${{ y }}"#, "cat <<EOF\n${{ x }}\nEOF", "echo $(echo ${{ x }})", r#"echo "\${{ x }}""#]
    {
        let mut spans = Vec::new();
        let mut pos = 0;
        while let Some(i) = script[pos..].find("${{") {
            let start = pos + i;
            let Some(j) = script[start..].find("}}") else { break };
            spans.push(ShSpan { start, end: start + j + 2 });
            pos = start + j + 2;
        }
        let got = analyze_shell_placeholders(script, &spans);
        assert_eq!(got.len(), spans.len(), "{script:?}");
        for g in got {
            assert!(g.cannot || g.quote != ShQuote::Unquoted || !g.unsafe_.is_empty(), "{script:?}");
        }
    }
}

#[test]
fn shell_words_cases() {
    let tests: &[(&str, &[&str])] = &[
        ("", &[]),
        ("--model opus", &["--model", "opus"]),
        (r#"--allowedTools "Bash(git diff:*),Edit"  --x"#, &["--allowedTools", "Bash(git diff:*),Edit", "--x"]),
        (r"--a 'it is' b\ c", &["--a", "it is", "b c"]),
        ("--a\n--b\r\n  --c", &["--a", "--b", "--c"]),
        (r#""" x"#, &["", "x"]),
        (r#"--p="a b""#, &["--p=a b"]),
        (r#""unterminated quote"#, &["unterminated quote"]),
    ];
    for (input, want) in tests {
        assert_eq!(shell_words(input), *want, "{input:?}");
    }
}

#[test]
fn split_tool_list_cases() {
    assert_eq!(
        split_tool_list("Bash(git diff:*),Edit Read\n  Bash(a, b)"),
        ["Bash(git diff:*)", "Edit", "Read", "Bash(a, b)"]
    );
}

#[test]
fn risky_tool_rule_cases() {
    for r in [
        "Bash",
        "Bash(*)",
        "Bash(:*)",
        "bash(*:*)",
        "Bash()",
        "Bash(python:*)",
        "Bash(python3 *)",
        "Bash(sh*)",
        "Bash(curl:*)",
        "Bash(xargs:*)",
        "Bash(aubx:*)",
        "Bash(python -c:*)",
        "Bash(node -e:*)",
        "Bash(bash -c *)",
        "Bash(curl -s:*)",
        "WebFetch",
        "WebFetch(*)",
        "WebFetch(domain:*)",
    ] {
        assert!(risky_tool_rule(r, "Bash", "WebFetch").is_some(), "{r:?} should be risky");
    }
    for r in [
        "Edit",
        "Read",
        "Bash(git diff:*)",
        "Bash(npm test)",
        "Bash(python -m pytest:*)",
        "Bash(python)",
        "Bash(python script.py:*)",
        "Bash(git log --oneline:*)",
        "Bash(npx prettier --check:*)",
        "WebFetch(domain:docs.github.com)",
        "Bashful",
        "Bash(gh issue view:*)",
        "mcp__github__get_issue",
    ] {
        assert_eq!(risky_tool_rule(r, "Bash", "WebFetch"), None, "{r:?} should be fine");
    }
    assert_eq!(risky_tool_rule("WebFetch", "Bash", ""), None, "the web tool must be ignored when the agent has none");
    assert!(risky_tool_rule("shell(bash:*)", "shell", "").is_some());
    assert!(risky_tool_rule("run_shell_command", "run_shell_command", "web_fetch").is_some());
}

#[test]
fn agent_table_is_consistent() {
    let mut seen = std::collections::HashSet::new();
    for a in AGENT_ACTIONS {
        assert!(
            a.name == a.name.to_lowercase() && !a.name.contains('@') && a.name.contains('/'),
            "{:?} is not a lower case owner/repo[/path]",
            a.name
        );
        assert!(seen.insert(a.name), "{:?} is listed twice", a.name);
        assert!(!a.title.is_empty() && a.source.starts_with("https://"), "{:?} needs a title and a source", a.name);
        for i in a.prompts.iter().chain(a.config) {
            assert_eq!(*i, i.to_lowercase(), "{:?}: input must be lower case", a.name);
        }
        for g in a.open_gate {
            assert!(a.gated, "{:?} has open gate inputs but is not gated", a.name);
            assert!(g.input == g.input.to_lowercase() && !g.wildcard.is_empty() && !g.who.is_empty(), "{:?}", a.name);
        }
    }
    assert_eq!(agent_action_names().len(), AGENT_ACTIONS.len());
}

#[test]
fn code_exec_table_is_consistent() {
    let mut seen = std::collections::HashSet::new();
    for e in CODE_EXEC_TABLE {
        assert!(e.action == e.action.to_lowercase() && e.action.matches('/').count() == 1, "{:?}", e.action);
        assert!(seen.insert(e.action), "{:?} is listed twice", e.action);
        assert!(e.source.starts_with("https://") && !e.inputs.is_empty(), "{:?}", e.action);
        for i in e.inputs {
            assert_eq!(*i, i.to_lowercase(), "{:?}", e.action);
            assert!(is_code_exec_input(&format!("{}@v1", e.action), i), "{:?}: {i:?} is not found", e.action);
        }
    }
    // An agent action is not in the table: its inputs are prompts, with their own message
    for a in AGENT_ACTIONS {
        assert!(!seen.contains(a.name), "{:?} is both an agent and a code input", a.name);
    }
}

/// Settings nested up to Go's limit of 10,000 levels are read without overflowing the stack, and deep values are
/// checked as shallow ones are.
#[test]
fn json_deep_nesting() {
    let nest = |n: usize, open: &str, inner: &str, close: &str| format!("{}{inner}{}", open.repeat(n), close.repeat(n));
    let doc = json::parse(nest(10000, "[", "", "]").as_bytes()).unwrap();
    assert!(matches!(doc, json::J::Arr(_)));
    assert!(json::parse(nest(10001, "[", "", "]").as_bytes()).is_err());
    let doc = format!(r#"{{"tools": {{"allowed": ["a"]}}, "x": {}}}"#, nest(9998, r#"{"a": "#, "{}", "}"));
    let d: Gemini = json::unmarshal(&json::parse(doc.as_bytes()).unwrap()).unwrap();
    assert_eq!(d.tools.allowed.get(), ["a"]);
    assert!(json::parse(format!(r#"{{"x": {}}}"#, nest(10000, r#"{"a": "#, "{}", "}")).as_bytes()).is_err());
    for inner in [
        "",
        "1",
        "[]",
        "{}",
        "[1, [2, {\"a\": [null, true, \"x\"]}], -1.5e3]",
        " { \"a\" : { } , \"b\" : [ ] } ",
        "[1,]",
        "[,1]",
        "[1 2]",
        "{\"a\" 1}",
        "{\"a\": 1,}",
        "{,}",
        "{1: 2}",
        "[\"a]",
        "[}",
        "{]",
        "[[]",
        "[]]",
        "{\"a\": }",
    ] {
        let shallow = json::parse(format!("[{inner}]").as_bytes());
        let deep = json::parse(nest(100, "[", inner, "]").as_bytes());
        assert_eq!(shallow.is_ok(), deep.is_ok(), "{inner:?}");
        let deep = json::parse(nest(100, r#"{"k": "#, &format!("[{inner}]"), "}").as_bytes());
        assert_eq!(shallow.is_ok(), deep.is_ok(), "{inner:?} in objects");
    }
}

/// `TestStripLooseJSON`.
#[test]
fn strip_loose_json_cases() {
    let src = "{\n  // comment\n  \"a\": [\"x,]\", \"y // not a comment\",\n  ], /* block */\n  \"b\": \"q\\\"\",\n}";
    #[derive(Default)]
    struct Doc {
        a: json::Strings,
        b: String,
    }
    impl json::Decode for Doc {
        fn decode(&mut self, v: &json::J, err: &mut bool) {
            json::decode_struct(v, err, &mut [("a", &mut self.a), ("b", &mut self.b)]);
        }
    }
    let doc: Doc = json::unmarshal(&json::parse(&strip_loose_json(src.as_bytes())).unwrap()).unwrap();
    assert_eq!(doc.a.get(), ["x,]", "y // not a comment"]);
    assert_eq!(doc.b, "q\"");
}

/// `struct { Tools struct { Allowed []string } }`, the settings of the Gemini CLI.
#[derive(Default)]
struct Gemini {
    tools: GeminiTools,
}

#[derive(Default)]
struct GeminiTools {
    allowed: json::Strings,
    core: json::Strings,
}

impl json::Decode for Gemini {
    fn decode(&mut self, v: &json::J, err: &mut bool) {
        json::decode_struct(v, err, &mut [("tools", &mut self.tools)]);
    }
}

impl json::Decode for GeminiTools {
    fn decode(&mut self, v: &json::J, err: &mut bool) {
        json::decode_struct(v, err, &mut [("allowed", &mut self.allowed), ("core", &mut self.core)]);
    }
}

/// What `json.Unmarshal` of Go 1.27 leaves in the struct (checked with a Go program), or `None` for an error.
#[test]
fn json_unmarshal_like_go() {
    for (src, want) in [
        (r#"{"tools": {"allowed": ["a"]}, "tools": {"core": ["c"]}}"#, Some((vec!["a"], vec!["c"]))),
        (r#"{"tools": {"allowed": ["a"]}, "TOOLS": {"Allowed": null}}"#, Some((vec![], vec![]))),
        (r#"{"tools": {"allowed": ["a"]}, "tools": null}"#, Some((vec!["a"], vec![]))),
        (r#"{"tools": {"allowed": ["a"]}, "tools": {"allowed": [null]}}"#, Some((vec!["a"], vec![]))),
        (r#"{"tools": {"allowed": ["a", "b"]}, "tools": {"allowed": ["c"]}}"#, Some((vec!["c"], vec![]))),
        (
            r#"{"tools": {"allowed": ["a", "b"], "allowed": ["c"], "allowed": [null, null, "d"]}}"#,
            Some((vec!["c", "b", "d"], vec![])),
        ),
        (r#"{"tools": {"allowed": ["a", "b"], "allowed": [], "allowed": [null, null]}}"#, Some((vec!["", ""], vec![]))),
        (
            r#"{"tools": {"allowed": ["a", "b"], "allowed": null, "allowed": [null, "x"]}}"#,
            Some((vec!["", "x"], vec![])),
        ),
        // ſ (U+017F) is s ignoring case, and members without a field are skipped without a type check
        (r#"{"toolſ": {"allowed": ["a"], "other": 1}, "other": [true]}"#, Some((vec!["a"], vec![]))),
        (r#"{"tools": {"allowed": [1]}, "tools": {"allowed": ["a"]}}"#, None),
        (r#"{"tools": {"allowed": 1}, "tools": {"allowed": ["a"]}}"#, None),
        (r#"{"tools": "x", "tools": {"allowed": ["a"]}}"#, None),
        (r#"{"tools": {"allowed": ["a"]}, "tools": []}"#, None),
        (r#"{"tools": {"allowed": ["a"]}, "tools": {"allowed": {}}}"#, None),
        ("[]", None),
        ("null", Some((vec![], vec![]))),
    ] {
        let got = json::unmarshal::<Gemini>(&json::parse(src.as_bytes()).unwrap())
            .ok()
            .map(|d| (d.tools.allowed.get().to_vec(), d.tools.core.get().to_vec()));
        let want = want.map(|(a, c)| {
            (a.into_iter().map(String::from).collect::<Vec<_>>(), c.into_iter().map(String::from).collect::<Vec<_>>())
        });
        assert_eq!(got, want, "{src}");
    }
}
