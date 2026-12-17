//! The tests of rule_argument_injection_test.go, _names_test.go and _agree_test.go.

use super::*;
use crate::rules::taint::flow::expr_is_name;
use crate::rules::taint::tests::{count, lint};

const CONFIG: &str = "rules:\n  argument-injection: error\n";

/// `countArgumentInjection`.
fn count_argument_injection(src: &str) -> usize {
    count(&lint(&[&FACTORY], src, CONFIG), "argument-injection")
}

/// `TestArgumentInjection`: the table of the rule. want is the number of findings.
#[test]
fn argument_injection() {
    const HEAD: &str = "on: issue_comment\npermissions: {}\njobs:\n  j:\n    runs-on: ubuntu-latest\n    steps:\n      - env:\n          BODY: ${{ github.event.comment.body }}\n          TITLE: ${{ github.event.issue.title }}\n          REF: ${{ github.head_ref }}\n          LIT: fixed\n          RUNREF: ${{ github.event.workflow_run.pull_requests[0].head.ref }}\n        run: |\n";
    let tests: &[(&str, &str, usize)] = &[
        ("sed replacement", "sed \"s/PLACEHOLDER/$BODY/g\" template.txt > out.txt", 1),
        ("sed -e", "sed -e \"s/a/$TITLE/\" file", 1),
        ("sed in place", "sed -i \"s|x|$BODY|\" file", 1),
        ("sed with braces and a flag", "sed -E \"s/a/${BODY}/\" file", 1),
        ("sed address", "sed -n \"/$TITLE/p\" file", 1),
        ("awk program", "awk \"BEGIN { print \\\"$BODY\\\" }\"", 1),
        ("awk after an option", "awk -v x=1 \"{ print \\\"$TITLE\\\" }\" file", 1),
        ("gawk", "gawk \"{ print \\\"$BODY\\\" }\" file", 1),
        ("find -exec with the value as the command", "find . -exec $BODY {} \\;", 1),
        ("find with a quoted value after the path", "find . \"$BODY\"", 1),
        ("find with a quoted value after a predicate that has no operand", "find . -delete \"$BODY\"", 1),
        ("find with a quoted value after the operand of a predicate", "find . -type f \"$TITLE\"", 1),
        ("find with a quoted value after several predicates", "find . -maxdepth 1 -name \"*.md\" \"$BODY\"", 1),
        ("find with the quoted value as the directory", "find \"$BODY\" -type f", 0),
        ("find with a quoted value as the operand of -name", "find . -name \"$BODY\"", 0),
        ("find with a quoted value as the operand of -type", "find . -type \"$BODY\"", 0),
        ("find with a quoted value as the operand of -newer", "find . -newer \"$BODY\"", 0),
        ("find with a quoted value as the operand of -printf", "find . -printf \"$BODY\"", 0),
        ("find with a quoted value as the argument of the command of -exec", "find . -exec echo \"$BODY\" ';'", 0),
        ("find with a quoted branch name", "find . \"$REF\"", 0),
        ("find with a literal in the place of a predicate", "find . \"-delete\"", 0),
        ("find with a debug option before a quoted path", "find -D tree \"$TITLE\" -type f", 0),
        ("find with an optimisation level before a quoted path", "find -O3 \"$TITLE\"", 0),
        ("find with the options before a quoted path", "find -H -D stat,tree -O2 \"$TITLE\" -name x", 0),
        ("find with an optimisation level and a quoted value after the path", "find -O3 . \"$TITLE\"", 1),
        ("find with a debug option and a quoted value after the path", "find -D tree . \"$BODY\"", 1),
        ("find with an unquoted value after the options", "find -O3 $TITLE -type f", 1),
        ("find with a quoted value after a predicate after the options", "find -O3 . -type f \"$TITLE\"", 1),
        ("find with a global option before the path", "find -H \"$LIT\" -name x", 0),
        ("find with a word that ends with an empty string", "find . -name x $TITLE\"\"", 1),
        ("find with a quoted fragment before the expansion", "find . \"a\"$TITLE", 1),
        ("find with a braced expansion and empty quotes", "find . ${TITLE}''", 1),
        ("find with the expansion inside the quotes", "find . \"x$TITLE\"", 0),
        ("find with the whole word quoted after the path", "find . \"$TITLE\"", 1),
        ("find with the whole word quoted after the operand of -name", "find . -name \"$TITLE\"", 0),
        ("find with the expansion in single quotes", "find . '$TITLE'", 0),
        ("find with an escaped dollar sign", "find . \\$TITLE", 0),
        ("find with an expansion after a quoted fragment that closes", "find . \"$TITLE\"$TITLE", 1),
        ("find with an unquoted value", "find . -name $TITLE", 1),
        ("git clone", "git clone \"$BODY\"", 1),
        ("git clone with a global option", "git -C dir clone \"$BODY\"", 1),
        ("git clone with a configuration", "git -c core.x=y clone \"$BODY\" dest", 1),
        ("git clone with the value before the end of the options", "git clone \"$BODY\" -- dest", 1),
        ("git clone with the value after the end of the options", "git clone url -- \"$BODY\"", 0),
        ("git clone with the value of an option", "git clone --branch \"$BODY\" url", 0),
        ("git clone with the value of a short option", "git clone -b \"$TITLE\" url", 0),
        ("another subcommand", "git checkout \"$BODY\"", 0),
        ("wget", "wget \"$BODY\"", 1),
        ("wget after an option", "wget -O out \"$BODY\"", 1),
        ("curl", "curl \"$TITLE\"", 1),
        ("curl after an option", "curl -o out.txt \"$TITLE\"", 1),
        ("a prefix assignment of another command does not change the value", "BODY=fixed true\ncurl \"$BODY\"", 1),
        ("an assignment of the script replaces the value", "BODY=fixed\ncurl \"$BODY\"", 0),
        ("an export of the script replaces the value", "export BODY=fixed\ncurl \"$BODY\"", 0),
        ("curl with the value of an option", "curl -d \"$BODY\" https://example.com", 0),
        ("curl with a header", "curl -H \"$BODY\" https://example.com", 0),
        ("tar is not modeled", "tar -czf out.tgz \"$BODY\"", 0),
        ("zip is not modeled", "zip out.zip \"$TITLE\"", 0),
        ("a literal program", "sed 's/a/b/' file", 0),
        ("a single quoted program that names the variable", "sed 's/a/$BODY/' file", 0),
        ("the name of a branch", "sed \"s/a/$REF/\" file", 0),
        ("a literal in a double quoted program", "sed \"s/a/$LIT/\" file", 0),
        ("the value is a file", "sed 's/a/b/' \"$BODY\"", 0),
        ("a program file", "awk -f prog.awk \"$BODY\"", 0),
        ("the value is a variable of awk", "awk -v v=\"$BODY\" '{ print v }' file", 0),
        ("the value is a pattern of find", "find . -name \"$TITLE\"", 0),
        ("the value is a directory of find", "find \"$TITLE\" -type f", 0),
        ("the end of the options", "curl -- \"$BODY\"", 0),
        ("the value is in the middle of the word", "curl \"dir/$BODY.tgz\"", 0),
        ("a url made of the value", "git clone \"https://example.com/$BODY\"", 0),
        ("git clone after --", "git clone -- \"$BODY\"", 0),
        ("an option that takes the value", "curl --output=\"$BODY\" https://example.com", 0),
        ("the name of a branch is not an option", "curl \"$REF\"", 0),
        ("a script file that is attached", "sed --file=prog.sed \"$BODY\"", 0),
        ("a short script file that is attached", "sed -fprog.sed \"$BODY\"", 0),
        ("an awk program file that is attached", "awk -fprog.awk \"$BODY\"", 0),
        ("a gawk program file", "gawk -E prog.awk \"$BODY\"", 0),
        ("BSD sed with the suffix of the backup", "sed -i '' \"s/a/$BODY/\" file", 1),
        ("BSD sed with the suffix and a file", "sed -i '' 's/a/b/' \"$BODY\"", 0),
        ("a pull request of the run is a branch", "sed \"s/a/$RUNREF/\" file", 0),
        ("another command", "echo \"$BODY\"", 0),
        ("cut down to letters and digits", "V=$(echo \"$BODY\" | tr -cd 'a-z0-9')\nsed \"s/a/$V/\" file", 0),
        ("cut down with an expansion", "sed \"s/a/${BODY//[^a-z0-9]/}/\" file", 0),
        ("validated", "[[ \"$BODY\" =~ ^[a-z0-9-]+$ ]] || exit 1\nsed \"s/a/$BODY/\" file", 0),
        (
            "a dot and a slash are enough to break the program",
            "V=$(echo \"$BODY\" | sed 's/[^a-z0-9./]//g')\nsed \"s/a/$V/\" file",
            1,
        ),
        ("an expression in the script", "sed \"s/a/${{ github.event.comment.body }}/\" file", 0),
    ];
    let mut failed = Vec::new();
    for (what, script, want) in tests {
        let body: String = script.split('\n').map(|l| format!("          {l}\n")).collect();
        let src = format!("{HEAD}{body}");
        let got = count_argument_injection(&src);
        if got != *want {
            failed.push(format!("{what}: {got} findings, want {want}\n{src}"));
        }
    }
    assert!(failed.is_empty(), "{}", failed.join("\n"));
}

/// `TestArgumentInjectionTextFromGh`.
#[test]
fn argument_injection_text_from_gh() {
    let src = "on: issue_comment\npermissions: {}\njobs:\n  j:\n    runs-on: ubuntu-latest\n    steps:\n      - env:\n          N: ${{ github.event.issue.number }}\n        run: |\n";
    for (script, want) in [
        (r#"T=$(gh pr view "$N" --json body --jq .body); sed "s/a/$T/" f"#, 1),
        (r#"T=$(gh pr view "$N" --json title --jq .title); sed "s/a/$T/" f"#, 1),
        (r#"T=$(gh pr view "$N" --json headRefName --jq .headRefName); sed "s/a/$T/" f"#, 0),
    ] {
        assert_eq!(count_argument_injection(&format!("{src}          {script}\n")), want, "{script}");
    }
}

/// `TestExprIsName`.
#[test]
fn expr_is_name_table() {
    for (expr, want) in [
        ("github.head_ref", true),
        ("github.event.pull_request.head.ref", true),
        ("github.event.workflow_run.pull_requests[0].head.ref", true),
        ("github.event.workflow_run.head_branch", true),
        ("github.event.issue.title", false),
        ("github.event.comment.body", false),
        ("github.event.pull_request.title || github.head_ref", false),
        ("github.repository", false),
    ] {
        assert_eq!(expr_is_name(expr), want, "{expr}");
    }
}

/// `TestArgumentInjectionNamesAgree`: what counts as the name of a branch, of a label or of an account is the same
/// for an expression of the workflow and for the output of a command of the script. The display name of an author or
/// of a committer is free text on both sides.
#[test]
fn argument_injection_names_agree() {
    const HEAD: &str = "on: issue_comment\npermissions: {}\njobs:\n  j:\n    runs-on: ubuntu-latest\n    steps:\n";
    const CHECKOUT: &str = "      - uses: actions/checkout@v4\n        with:\n          ref: ${{ github.event.pull_request.head.sha || github.head_ref }}\n";
    const SED: &str = "          sed \"s/x/$V/\" file\n";
    let expr_step = |expr: &str| format!("      - env:\n          V: ${{{{ {expr} }}}}\n        run: |\n{SED}");
    let script_step = |cmd: &str| {
        format!(
            "{CHECKOUT}      - env:\n          N: ${{{{ github.event.issue.number }}}}\n          R: ${{{{ github.repository }}}}\n          GH_TOKEN: ${{{{ github.token }}}}\n        run: |\n          V=$({cmd})\n{SED}"
        )
    };
    let tests: Vec<(&str, String, usize)> = vec![
        // an expression of the workflow
        ("expression: the name of the head branch", expr_step("github.head_ref"), 0),
        ("expression: the login of the author", expr_step("github.event.pull_request.user.login"), 0),
        ("expression: the name of a label", expr_step("github.event.label.name"), 0),
        ("expression: the name of the author of the head commit", expr_step("github.event.head_commit.author.name"), 1),
        (
            "expression: the name of the committer of the head commit",
            expr_step("github.event.head_commit.committer.name"),
            1,
        ),
        ("expression: the title", expr_step("github.event.issue.title"), 1),
        // the output of a command
        ("script: the current branch", script_step("git branch --show-current"), 0),
        ("script: the abbreviated ref", script_step("git rev-parse --abbrev-ref HEAD"), 0),
        (
            "script: the login of the author of a pull request",
            script_step("gh pr view \"$N\" --json author --jq .author.login"),
            0,
        ),
        (
            "script: the head branch of a pull request",
            script_step("gh pr view \"$N\" --json headRefName --jq .headRefName"),
            0,
        ),
        ("script: the name of the author of a commit", script_step("git log -1 --format=%an"), 1),
        ("script: the name of the committer of a commit", script_step("git log -1 --pretty=format:%cn"), 1),
        (
            "script: the name of the author of a pull request",
            script_step("gh pr view \"$N\" --json author --jq .author.name"),
            1,
        ),
        ("script: the author of a pull request without a filter", script_step("gh pr view \"$N\" --json author"), 1),
        (
            "script: the login of the user of a pull request",
            script_step("gh api \"repos/$R/pulls/$N\" --jq .user.login"),
            0,
        ),
        ("script: the login of an assignee", script_step("gh api \"repos/$R/issues/$N\" --jq .assignee.login"), 0),
        (
            "script: the name of the user of a pull request",
            script_step("gh api \"repos/$R/pulls/$N\" --jq .user.name"),
            1,
        ),
        ("script: the user object of a pull request", script_step("gh api \"repos/$R/pulls/$N\" --jq .user"), 1),
        (
            "script: the email of the user of a pull request",
            script_step("gh api \"repos/$R/pulls/$N\" --jq .user.email"),
            1,
        ),
        ("script: the name of an assignee", script_step("gh api \"repos/$R/issues/$N\" --jq .assignee.name"), 1),
        ("script: the bio of the merger", script_step("gh api \"repos/$R/pulls/$N\" --jq .merged_by.bio"), 1),
        ("script: the title of a pull request", script_step("gh pr view \"$N\" --json title --jq .title"), 1),
        ("script: the subject of a commit", script_step("git log -1 --format=%s"), 1),
    ];
    let mut failed = Vec::new();
    for (what, steps, want) in &tests {
        let src = format!("{HEAD}{steps}");
        let got = count_argument_injection(&src);
        if got != *want {
            failed.push(format!("{what}: {got} findings, want {want}\n{src}"));
        }
    }
    assert!(failed.is_empty(), "{}", failed.join("\n"));
}
