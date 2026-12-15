//! The test helpers of the family, and the tests of script_taint.go (script_taint_test.go,
//! script_taint_users_test.go).

use std::sync::Arc;

use jactionlint_core::Error;

use crate::pass::Visitor;
use crate::rule::{RuleEnv, RuleFactory};

/// Lints the source with the rules of the factories, as `lintBatchD` does with the configuration given as YAML
/// (`rules: ...`), and returns the findings sorted by position and without duplicates, as the linter does. A path that ends with action.yml or action.yaml is
/// read as the metadata of an action.
pub(crate) fn lint_path(path: &str, factories: &[&RuleFactory], src: &str, config: &str) -> Vec<Error> {
    lint_in(path, None, factories, src, config)
}

/// [`lint_path`] in a project with the root directory.
pub(crate) fn lint_in(
    path: &str,
    root: Option<&str>,
    factories: &[&RuleFactory],
    src: &str,
    config: &str,
) -> Vec<Error> {
    let action = path.ends_with("action.yml") || path.ends_with("action.yaml");
    let (w, mut errs) =
        if action { jactionlint_workflow::action::parse_action(src) } else { jactionlint_workflow::parse(src) };
    // a file that does not parse has only the errors of the parser, as in v2
    let Some(w) = w else { return errs };
    let cfg = Arc::new(jactionlint_config::parse_config(config.as_bytes()).unwrap());
    let mut env = RuleEnv::new(path, src.as_bytes(), "/");
    env.action = action;
    env.config = Some(cfg.clone());
    env.project_root = root;
    let mut rules = Vec::new();
    for f in factories {
        if action && !f.runs_on_actions() {
            continue;
        }
        rules.extend((f.new)(&mut env));
    }
    for r in rules.iter_mut() {
        r.base_mut().set_config(cfg.clone());
    }
    let mut v = Visitor::new();
    for r in rules.iter_mut() {
        v.add_pass(r.as_mut());
    }
    v.visit(&w).unwrap();
    errs.extend(rules.iter_mut().flat_map(|r| r.base_mut().take_errs()));
    errs.sort_by_key(|e| (e.line, e.column));
    // the linter drops a finding that repeats another at the same place
    let mut seen = std::collections::HashSet::new();
    errs.retain(|e| seen.insert((e.line, e.column, e.message.clone())));
    errs
}

/// [`lint_path`] of a workflow.
pub(crate) fn lint(factories: &[&RuleFactory], src: &str, config: &str) -> Vec<Error> {
    lint_path("test.yaml", factories, src, config)
}

/// The number of findings with the ID.
pub(crate) fn count(errs: &[Error], id: &str) -> usize {
    errs.iter().filter(|e| e.id == id).count()
}

/// The configuration of the tests of the family (`allBatchDRules`): the rules of the family at the level error.
pub(crate) const ALL_RULES: &str = "rules:\n  github-env: error\n  command-injection: error\n  argument-injection: error\n  output-clobbering: error\n  unredacted-secrets: error\n  use-trusted-publishing: error\n";

/// The script indented as the block of `run: |` of the steps of the tests.
pub(crate) fn indent(script: &str) -> String {
    script.split('\n').map(|l| format!("          {l}\n")).collect()
}

/// `countScriptTaint`.
fn count_script_taint(id: &str, src: &str) -> usize {
    use crate::rules::{command_injection, github_env, output_clobbering};
    let config = "rules:\n  github-env: error\n  command-injection: error\n  output-clobbering: error\n";
    count(&lint(&[&github_env::FACTORY, &command_injection::FACTORY, &output_clobbering::FACTORY], src, config), id)
}

/// `TestScriptTaintSources`: the output of gh and git that holds text of outsiders reaches the same sinks as an input
/// of the event. rule is the rule that is asked, and the script has the sink after the line that is under test.
#[test]
fn script_taint_sources() {
    const HEAD: &str = "on: issue_comment\npermissions: {}\njobs:\n  j:\n    runs-on: ubuntu-latest\n    steps:\n";
    let tests: &[(&str, &str, &str, &str, usize)] = &[
        (
            "the title of a pull request",
            "",
            "V=$(gh pr view \"$N\" --json title --jq .title)\necho \"V=$V\" >> \"$GITHUB_ENV\"",
            "github-env",
            1,
        ),
        (
            "the title with -q and a template",
            "",
            "V=$(gh pr view \"$N\" --json title -q '.title')\necho \"V=$V\" >> \"$GITHUB_ENV\"",
            "github-env",
            1,
        ),
        (
            "in the write",
            "",
            "echo \"V=$(gh pr view \"$N\" --json title --jq .title)\" >> \"$GITHUB_ENV\"",
            "github-env",
            1,
        ),
        (
            "the branch of a pull request is one line that cannot add a variable",
            "",
            "V=$(gh pr view \"$N\" --json headRefName --jq .headRefName)\necho \"V=$V\" >> \"$GITHUB_ENV\"",
            "github-env",
            0,
        ),
        (
            "the body of an issue",
            "",
            "V=$(gh issue view \"$N\" --json title,body --jq .body)\necho \"V=$V\" >> \"$GITHUB_ENV\"",
            "github-env",
            1,
        ),
        (
            "the comments",
            "",
            "V=$(gh pr view \"$N\" --json comments --jq '.comments[].body')\necho \"V=$V\" >> \"$GITHUB_ENV\"",
            "github-env",
            1,
        ),
        (
            "the files",
            "",
            "V=$(gh pr view \"$N\" --json files --jq '.files[].path')\necho \"V=$V\" >> \"$GITHUB_ENV\"",
            "github-env",
            1,
        ),
        (
            "the author is a name",
            "",
            "V=$(gh pr view \"$N\" --json author --jq .author.login)\necho \"V=$V\" >> \"$GITHUB_ENV\"",
            "github-env",
            0,
        ),
        (
            "without a filter",
            "",
            "V=$(gh pr view \"$N\" --json title,body)\necho \"V=$V\" >> \"$GITHUB_ENV\"",
            "github-env",
            1,
        ),
        (
            "the api, a title",
            "",
            "V=$(gh api \"repos/$R/pulls/$N\" --jq .title)\necho \"V=$V\" >> \"$GITHUB_ENV\"",
            "github-env",
            1,
        ),
        (
            "the api, the head refs of the pulls of a commit, the first line",
            "",
            "V=$(gh api -H 'Accept: application/vnd.github+json' \"/repos/$R/commits/$S/pulls\" --jq '.[].head.ref' | head -n 1)\necho \"V=$V\" >> \"$GITHUB_ENV\"",
            "github-env",
            0,
        ),
        (
            "the same, evaluated",
            "",
            "V=$(gh api -H 'Accept: application/vnd.github+json' \"/repos/$R/commits/$S/pulls\" --jq '.[].head.ref' | head -n 1)\neval \"git checkout $V\"",
            "command-injection",
            1,
        ),
        (
            "the api, the head ref of a pull request",
            "",
            "V=$(gh api \"repos/$R/pulls/$N\" --jq .head.ref)\necho \"V=$V\" >> \"$GITHUB_ENV\"",
            "github-env",
            0,
        ),
        (
            "the api, the body of an issue",
            "",
            "V=$(gh api repos/$R/issues/$N --jq .body)\necho \"V=$V\" >> \"$GITHUB_ENV\"",
            "github-env",
            1,
        ),
        (
            "the api, the comments",
            "",
            "V=$(gh api repos/$R/issues/$N/comments --jq '.[].body')\necho \"V=$V\" >> \"$GITHUB_ENV\"",
            "github-env",
            1,
        ),
        (
            "the api with the repository and the number as expressions",
            "",
            "V=$(gh api repos/${{ github.repository }}/pulls/${{ github.event.number }} --jq .title)\necho \"V=$V\" >> \"$GITHUB_ENV\"",
            "github-env",
            1,
        ),
        (
            "the api, the comments with expressions",
            "",
            "V=$(gh api repos/${{ github.repository }}/issues/${{ github.event.number }}/comments --jq '.[].body')\necho \"V=$V\" >> \"$GITHUB_ENV\"",
            "github-env",
            1,
        ),
        (
            "the api, a number with expressions",
            "",
            "V=$(gh api repos/${{ github.repository }}/pulls/${{ github.event.number }} --jq .number)\necho \"V=$V\" >> \"$GITHUB_ENV\"",
            "github-env",
            0,
        ),
        (
            "the api, the whole object",
            "",
            "V=$(gh api repos/$R/pulls/$N)\necho \"V=$V\" >> \"$GITHUB_ENV\"",
            "github-env",
            1,
        ),
        (
            "a variable that holds it, read by another command",
            "",
            "J=$(gh pr view \"$N\" --json title --jq .title)\nV=\"x-$J\"\necho \"V=$V\" >> \"$GITHUB_ENV\"",
            "github-env",
            1,
        ),
        (
            "the api with a filter in a variable",
            "",
            "V=$(gh api \"repos/$R/pulls/$N\" --jq \"$F\")\necho \"V=$V\" >> \"$GITHUB_ENV\"",
            "github-env",
            1,
        ),
        (
            "the pr view with a filter in a variable",
            "",
            "V=$(gh pr view \"$N\" --json body --jq \"$F\")\necho \"V=$V\" >> \"$GITHUB_ENV\"",
            "github-env",
            1,
        ),
        (
            "the api with a query",
            "",
            "V=$(gh api \"repos/$R/pulls?state=open\" --jq '.[].title')\necho \"V=$V\" >> \"$GITHUB_ENV\"",
            "github-env",
            1,
        ),
        (
            "the api with a filter that names no property",
            "",
            "V=$(gh api \"repos/$R/pulls/$N\" --jq .)\necho \"V=$V\" >> \"$GITHUB_ENV\"",
            "github-env",
            1,
        ),
        (
            "the api for the pulls of a commit",
            "",
            "V=$(gh api \"repos/$R/commits/$S/pulls\" --jq '.[].title')\necho \"V=$V\" >> \"$GITHUB_ENV\"",
            "github-env",
            1,
        ),
        (
            "the api for the pulls of a commit, the numbers",
            "",
            "V=$(gh api \"repos/$R/commits/$S/pulls\" --jq '.[].number')\necho \"V=$V\" >> \"$GITHUB_ENV\"",
            "github-env",
            1,
        ),
        (
            "the comments as a parent field",
            "",
            "V=$(gh pr view \"$N\" --json comments --jq .comments)\necho \"V=$V\" >> \"$GITHUB_ENV\"",
            "github-env",
            1,
        ),
        (
            "the files as a parent field",
            "",
            "V=$(gh pr view \"$N\" --json files --jq '.files')\necho \"V=$V\" >> \"$GITHUB_ENV\"",
            "github-env",
            1,
        ),
        (
            "the whole object",
            "",
            "V=$(gh pr view \"$N\" --json body --jq .)\necho \"V=$V\" >> \"$GITHUB_ENV\"",
            "github-env",
            1,
        ),
        (
            "the number of comments",
            "",
            "V=$(gh pr view \"$N\" --json comments --jq '.comments | length')\necho \"V=$V\" >> \"$GITHUB_ENV\"",
            "github-env",
            0,
        ),
        (
            "a number",
            "",
            "V=$(gh pr view \"$N\" --json number --jq .number)\necho \"V=$V\" >> \"$GITHUB_ENV\"",
            "github-env",
            0,
        ),
        (
            "the state",
            "",
            "V=$(gh pr view \"$N\" --json state,mergeable -q .state)\necho \"V=$V\" >> \"$GITHUB_ENV\"",
            "github-env",
            0,
        ),
        (
            "a filter that selects a number out of the text fields",
            "",
            "V=$(gh pr view \"$N\" --json title,body --jq .number)\necho \"V=$V\" >> \"$GITHUB_ENV\"",
            "github-env",
            0,
        ),
        (
            "the api, a number",
            "",
            "V=$(gh api repos/$R/pulls/$N --jq .number)\necho \"V=$V\" >> \"$GITHUB_ENV\"",
            "github-env",
            0,
        ),
        (
            "the api, the runs",
            "",
            "V=$(gh api repos/$R/actions/runs --jq '.workflow_runs[0].name')\necho \"V=$V\" >> \"$GITHUB_ENV\"",
            "github-env",
            0,
        ),
        (
            "a release",
            "",
            "V=$(gh release view --json tagName --jq .tagName)\necho \"V=$V\" >> \"$GITHUB_ENV\"",
            "github-env",
            0,
        ),
        (
            "the repository",
            "",
            "V=$(gh repo view --json name --jq .name)\necho \"V=$V\" >> \"$GITHUB_ENV\"",
            "github-env",
            0,
        ),
        (
            "cut down to a set",
            "",
            "V=$(gh pr view \"$N\" --json title --jq .title | tr -cd 'a-z0-9-')\necho \"V=$V\" >> \"$GITHUB_ENV\"",
            "github-env",
            0,
        ),
        (
            "cut down to one line",
            "",
            "V=$(gh pr view \"$N\" --json title --jq .title | tr -d '\\n')\necho \"V=$V\" >> \"$GITHUB_ENV\"",
            "github-env",
            0,
        ),
        ("printed only", "", "V=$(gh pr view \"$N\" --json title --jq .title)\necho \"$V\"", "github-env", 0),
        (
            "a checked value",
            "",
            "V=$(gh pr view \"$N\" --json title --jq .title)\n[[ \"$V\" =~ ^[a-z]+$ ]] || exit 1\necho \"V=$V\" >> \"$GITHUB_ENV\"",
            "github-env",
            0,
        ),
        (
            "the subject of the commit",
            "      - uses: actions/checkout@v4\n        with:\n          ref: ${{ github.event.pull_request.head.sha || github.head_ref }}\n",
            "V=$(git log -1 --format=%s)\necho \"V=$V\" >> \"$GITHUB_ENV\"",
            "github-env",
            1,
        ),
        (
            "the body of the commit",
            "      - uses: actions/checkout@v4\n        with:\n          ref: ${{ github.event.pull_request.head.sha || github.head_ref }}\n",
            "V=$(git log -1 --pretty=%B)\necho \"V=$V\" >> \"$GITHUB_ENV\"",
            "github-env",
            1,
        ),
        (
            "the author of the commit is a name",
            "      - uses: actions/checkout@v4\n        with:\n          ref: ${{ github.event.pull_request.head.sha || github.head_ref }}\n",
            "V=$(git log -1 --pretty=format:'%an')\necho \"V=$V\" >> \"$GITHUB_ENV\"",
            "github-env",
            0,
        ),
        (
            "the email of the author of the commit",
            "      - uses: actions/checkout@v4\n        with:\n          ref: ${{ github.event.pull_request.head.sha || github.head_ref }}\n",
            "V=$(git log -1 --pretty=format:'%ae')\necho \"V=$V\" >> \"$GITHUB_ENV\"",
            "github-env",
            1,
        ),
        (
            "show",
            "      - uses: actions/checkout@v4\n        with:\n          ref: ${{ github.event.pull_request.head.sha || github.head_ref }}\n",
            "V=$(git show -s --format=%B)\necho \"V=$V\" >> \"$GITHUB_ENV\"",
            "github-env",
            1,
        ),
        (
            "the changed files",
            "      - uses: actions/checkout@v4\n        with:\n          ref: ${{ github.event.pull_request.head.sha || github.head_ref }}\n",
            "V=$(git diff --name-only HEAD~1)\necho \"V=$V\" >> \"$GITHUB_ENV\"",
            "github-env",
            1,
        ),
        (
            "diff-tree",
            "      - uses: actions/checkout@v4\n        with:\n          ref: ${{ github.event.pull_request.head.sha || github.head_ref }}\n",
            "V=$(git diff-tree --no-commit-id --name-only HEAD -r)\necho \"V=$V\" >> \"$GITHUB_ENV\"",
            "github-env",
            1,
        ),
        (
            "the branch of the checkout",
            "      - uses: actions/checkout@v4\n        with:\n          ref: ${{ github.event.pull_request.head.sha || github.head_ref }}\n",
            "V=$(git branch --show-current)\necho \"V=$V\" >> \"$GITHUB_ENV\"",
            "github-env",
            0,
        ),
        (
            "the abbreviated ref",
            "      - uses: actions/checkout@v4\n        with:\n          ref: ${{ github.event.pull_request.head.sha || github.head_ref }}\n",
            "V=$(git rev-parse --abbrev-ref HEAD)\necho \"V=$V\" >> \"$GITHUB_ENV\"",
            "github-env",
            0,
        ),
        (
            "after gh pr checkout in the script",
            "",
            "gh pr checkout \"$N\"\nV=$(git log -1 --format=%s)\necho \"V=$V\" >> \"$GITHUB_ENV\"",
            "github-env",
            1,
        ),
        (
            "after a fetch of the pull request",
            "",
            "git fetch origin refs/pull/$N/head:pr\nV=$(git log -1 --format=%s pr)\necho \"V=$V\" >> \"$GITHUB_ENV\"",
            "github-env",
            1,
        ),
        (
            "after gh pr checkout in an earlier step",
            "      - run: gh pr checkout \"$N\"\n",
            "V=$(git log -1 --format=%s)\necho \"V=$V\" >> \"$GITHUB_ENV\"",
            "github-env",
            1,
        ),
        (
            "a checkout of the repository of the fork",
            "      - uses: actions/checkout@v4\n        with:\n          repository: ${{ github.event.pull_request.head.repo.full_name }}\n",
            "V=$(git log -1 --format=%s)\necho \"V=$V\" >> \"$GITHUB_ENV\"",
            "github-env",
            1,
        ),
        (
            "an earlier step that only names a url of a pull request",
            "      - run: echo \"see https://github.com/o/r/pull/123/head\"\n",
            "V=$(git log -1 --format=%s)\necho \"V=$V\" >> \"$GITHUB_ENV\"",
            "github-env",
            0,
        ),
        (
            "an earlier step that only comments the checkout",
            "      - run: |\n          # gh pr checkout 1\n          echo hi\n",
            "V=$(git log -1 --format=%s)\necho \"V=$V\" >> \"$GITHUB_ENV\"",
            "github-env",
            0,
        ),
        (
            "an earlier step that prints the text of a checkout",
            "      - run: echo 'gh pr checkout 1 and refs/pull/1/head'\n",
            "V=$(git log -1 --format=%s)\necho \"V=$V\" >> \"$GITHUB_ENV\"",
            "github-env",
            0,
        ),
        (
            "an earlier step that fetches the pull request",
            "      - run: git fetch origin pull/$N/head:pr\n",
            "V=$(git log -1 --format=%s)\necho \"V=$V\" >> \"$GITHUB_ENV\"",
            "github-env",
            1,
        ),
        (
            "an earlier step that fetches the pull request by an expression",
            "      - run: git fetch origin pull/${{ github.event.number }}/head:pr\n",
            "V=$(git log -1 --format=%s)\necho \"V=$V\" >> \"$GITHUB_ENV\"",
            "github-env",
            1,
        ),
        (
            "an earlier step that fetches the pull request by an expression without spaces",
            "      - run: git fetch origin +refs/pull/${{github.event.number}}/merge\n",
            "V=$(git log -1 --format=%s)\necho \"V=$V\" >> \"$GITHUB_ENV\"",
            "github-env",
            1,
        ),
        (
            "the script that fetches the pull request by an expression",
            "",
            "git fetch origin pull/${{ github.event.number }}/head:pr\nV=$(git log -1 --format=%s)\necho \"V=$V\" >> \"$GITHUB_ENV\"",
            "github-env",
            1,
        ),
        (
            "an earlier step that fetches a branch",
            "      - run: git fetch origin pull-${{ github.event.number }}\n",
            "V=$(git log -1 --format=%s)\necho \"V=$V\" >> \"$GITHUB_ENV\"",
            "github-env",
            0,
        ),
        (
            "an earlier step that fetches the ref of the pull request",
            "      - run: git fetch origin +refs/pull/$N/merge\n",
            "V=$(git log -1 --format=%s)\necho \"V=$V\" >> \"$GITHUB_ENV\"",
            "github-env",
            1,
        ),
        (
            "a url in the script before the git command",
            "",
            "echo https://github.com/o/r/pull/1/head\nV=$(git log -1 --format=%s)\necho \"V=$V\" >> \"$GITHUB_ENV\"",
            "github-env",
            0,
        ),
        (
            "a checkout in a group of steps that ran before",
            "      - parallel:\n          - uses: actions/checkout@v4\n            with:\n              ref: ${{ github.event.pull_request.head.sha || github.head_ref }}\n          - run: echo hi\n",
            "V=$(git log -1 --format=%s)\necho \"V=$V\" >> \"$GITHUB_ENV\"",
            "github-env",
            1,
        ),
        (
            "gh pr checkout in a group of steps that ran before",
            "      - parallel:\n          - run: gh pr checkout \"$N\"\n",
            "V=$(git log -1 --format=%s)\necho \"V=$V\" >> \"$GITHUB_ENV\"",
            "github-env",
            1,
        ),
        (
            "a group of steps that checks out nothing",
            "      - parallel:\n          - run: echo hi\n",
            "V=$(git log -1 --format=%s)\necho \"V=$V\" >> \"$GITHUB_ENV\"",
            "github-env",
            0,
        ),
        (
            "the display name of a user is one line for the environment",
            "",
            "V=$(gh api \"repos/$R/pulls/$N\" --jq .user.name)\necho \"V=$V\" >> \"$GITHUB_ENV\"",
            "github-env",
            0,
        ),
        (
            "the display name of a user is run by eval",
            "",
            "V=$(gh api \"repos/$R/pulls/$N\" --jq .user.name)\neval \"echo $V\"",
            "command-injection",
            1,
        ),
        (
            "a path named diff is not git diff",
            "      - uses: actions/checkout@v4\n        with:\n          ref: ${{ github.event.pull_request.head.sha || github.head_ref }}\n",
            "V=$(git add diff)\necho \"V=$V\" >> \"$GITHUB_ENV\"",
            "github-env",
            0,
        ),
        (
            "a path named log is not git log",
            "      - uses: actions/checkout@v4\n        with:\n          ref: ${{ github.event.pull_request.head.sha || github.head_ref }}\n",
            "V=$(git restore log --source=HEAD)\necho \"V=$V\" >> \"$GITHUB_ENV\"",
            "github-env",
            0,
        ),
        (
            "a branch named show is not git show",
            "      - uses: actions/checkout@v4\n        with:\n          ref: ${{ github.event.pull_request.head.sha || github.head_ref }}\n",
            "V=$(git checkout show)\necho \"V=$V\" >> \"$GITHUB_ENV\"",
            "github-env",
            0,
        ),
        (
            "the directory option before the subcommand",
            "      - uses: actions/checkout@v4\n        with:\n          ref: ${{ github.event.pull_request.head.sha || github.head_ref }}\n",
            "V=$(git -C sub diff --name-only)\necho \"V=$V\" >> \"$GITHUB_ENV\"",
            "github-env",
            1,
        ),
        (
            "a directory named like a subcommand",
            "      - uses: actions/checkout@v4\n        with:\n          ref: ${{ github.event.pull_request.head.sha || github.head_ref }}\n",
            "V=$(git -C diff add x)\necho \"V=$V\" >> \"$GITHUB_ENV\"",
            "github-env",
            0,
        ),
        (
            "a config option before the subcommand",
            "      - uses: actions/checkout@v4\n        with:\n          ref: ${{ github.event.pull_request.head.sha || github.head_ref }}\n",
            "V=$(git -c core.pager=cat log -1 --format=%s)\necho \"V=$V\" >> \"$GITHUB_ENV\"",
            "github-env",
            1,
        ),
        (
            "no pager before the subcommand",
            "      - uses: actions/checkout@v4\n        with:\n          ref: ${{ github.event.pull_request.head.sha || github.head_ref }}\n",
            "V=$(git --no-pager diff --name-only)\necho \"V=$V\" >> \"$GITHUB_ENV\"",
            "github-env",
            1,
        ),
        (
            "git-dir with an equal sign",
            "      - uses: actions/checkout@v4\n        with:\n          ref: ${{ github.event.pull_request.head.sha || github.head_ref }}\n",
            "V=$(git --git-dir=.git log -1 --format=%s)\necho \"V=$V\" >> \"$GITHUB_ENV\"",
            "github-env",
            1,
        ),
        (
            "git-dir with its own word",
            "      - uses: actions/checkout@v4\n        with:\n          ref: ${{ github.event.pull_request.head.sha || github.head_ref }}\n",
            "V=$(git --git-dir .git show -s --format=%B)\necho \"V=$V\" >> \"$GITHUB_ENV\"",
            "github-env",
            1,
        ),
        (
            "work-tree before the subcommand",
            "      - uses: actions/checkout@v4\n        with:\n          ref: ${{ github.event.pull_request.head.sha || github.head_ref }}\n",
            "V=$(git --work-tree=. --no-pager diff)\necho \"V=$V\" >> \"$GITHUB_ENV\"",
            "github-env",
            1,
        ),
        (
            "a subcommand that is not known after global options",
            "      - uses: actions/checkout@v4\n        with:\n          ref: ${{ github.event.pull_request.head.sha || github.head_ref }}\n",
            "V=$(git -C diff status)\necho \"V=$V\" >> \"$GITHUB_ENV\"",
            "github-env",
            0,
        ),
        (
            "without a checkout of the pull request",
            "",
            "V=$(git log -1 --format=%s)\necho \"V=$V\" >> \"$GITHUB_ENV\"",
            "github-env",
            0,
        ),
        (
            "a checkout of the repository",
            "      - uses: actions/checkout@v4\n",
            "V=$(git log -1 --format=%s)\necho \"V=$V\" >> \"$GITHUB_ENV\"",
            "github-env",
            0,
        ),
        (
            "the sha is not free text",
            "      - uses: actions/checkout@v4\n        with:\n          ref: ${{ github.event.pull_request.head.sha || github.head_ref }}\n",
            "V=$(git rev-parse HEAD)\necho \"V=$V\" >> \"$GITHUB_ENV\"",
            "github-env",
            0,
        ),
        (
            "the commit date",
            "      - uses: actions/checkout@v4\n        with:\n          ref: ${{ github.event.pull_request.head.sha || github.head_ref }}\n",
            "V=$(git log -1 --format=%cd)\necho \"V=$V\" >> \"$GITHUB_ENV\"",
            "github-env",
            0,
        ),
        (
            "the checkout comes later",
            "",
            "V=$(git log -1 --format=%s)\necho \"V=$V\" >> \"$GITHUB_ENV\"",
            "github-env",
            0,
        ),
        (
            "eval of a branch",
            "",
            "V=$(gh pr view \"$N\" --json headRefName --jq .headRefName)\neval \"git checkout $V\"",
            "command-injection",
            1,
        ),
        (
            "bash -c of a title",
            "",
            "V=$(gh pr view \"$N\" --json title --jq .title)\nbash -c \"echo $V\"",
            "command-injection",
            1,
        ),
        (
            "a quoted argument is fine",
            "",
            "V=$(gh pr view \"$N\" --json title --jq .title)\ngit checkout \"$V\"",
            "command-injection",
            0,
        ),
        (
            "a number is fine",
            "",
            "V=$(gh pr view \"$N\" --json number --jq .number)\neval \"echo $V\"",
            "command-injection",
            0,
        ),
        (
            "eval of the branch of the checkout",
            "      - uses: actions/checkout@v4\n        with:\n          ref: ${{ github.event.pull_request.head.sha || github.head_ref }}\n",
            "V=$(git branch --show-current)\neval \"echo $V\"",
            "command-injection",
            1,
        ),
        (
            "eval of the author",
            "",
            "V=$(gh pr view \"$N\" --json author --jq .author.login)\neval \"echo $V\"",
            "command-injection",
            1,
        ),
        (
            "the branch in a record of the output file",
            "",
            "V=$(gh pr view \"$N\" --json headRefName --jq .headRefName)\necho \"b=$V\" >> \"$GITHUB_OUTPUT\"",
            "output-clobbering",
            0,
        ),
        (
            "eval of the commit message",
            "      - uses: actions/checkout@v4\n        with:\n          ref: ${{ github.event.pull_request.head.sha || github.head_ref }}\n",
            "V=$(git log -1 --format=%B)\neval \"echo $V\"",
            "command-injection",
            1,
        ),
    ];
    let mut failed = Vec::new();
    for (what, pre, script, rule, want) in tests {
        let src = format!(
            "{HEAD}{pre}      - env:\n          N: ${{{{ github.event.issue.number }}}}\n          R: ${{{{ github.repository }}}}\n          S: ${{{{ github.sha }}}}\n        run: |\n{}",
            indent(script)
        );
        let got = count_script_taint(rule, &src);
        if got != *want {
            failed.push(format!("{what}: {got} findings of {rule}, want {want}\n{src}"));
        }
    }
    assert!(failed.is_empty(), "{}", failed.join("\n"));
}

/// `TestScriptTaintParallelCheckout`: the steps of a group run together, so a checkout of the group does not come
/// before the other steps of the same group, but it does come before the steps after the group.
#[test]
fn script_taint_parallel_checkout() {
    const HEAD: &str = "on: issue_comment\npermissions: {}\njobs:\n  j:\n    runs-on: ubuntu-latest\n    steps:\n";
    let tests: &[(&str, &str, usize)] = &[
        (
            "the checkout and the use in one group",
            "      - parallel:\n          - uses: actions/checkout@v4\n            with:\n              ref: ${{ github.event.pull_request.head.sha || github.head_ref }}\n          - run: |\n              V=$(git log -1 --format=%s)\n              echo \"V=$V\" >> \"$GITHUB_ENV\"\n",
            0,
        ),
        (
            "the use and the checkout in one group",
            "      - parallel:\n          - run: |\n              V=$(git log -1 --format=%s)\n              echo \"V=$V\" >> \"$GITHUB_ENV\"\n          - uses: actions/checkout@v4\n            with:\n              ref: ${{ github.event.pull_request.head.sha || github.head_ref }}\n",
            0,
        ),
        (
            "the checkout in a group before the use in another",
            "      - parallel:\n          - uses: actions/checkout@v4\n            with:\n              ref: ${{ github.event.pull_request.head.sha || github.head_ref }}\n      - parallel:\n          - run: |\n              V=$(git log -1 --format=%s)\n              echo \"V=$V\" >> \"$GITHUB_ENV\"\n",
            1,
        ),
        (
            "the checkout in a step before the group of the use",
            "      - uses: actions/checkout@v4\n        with:\n          ref: ${{ github.event.pull_request.head.sha || github.head_ref }}\n      - parallel:\n          - run: |\n              V=$(git log -1 --format=%s)\n              echo \"V=$V\" >> \"$GITHUB_ENV\"\n",
            1,
        ),
        (
            "the checkout in a group after the use",
            "      - parallel:\n          - run: |\n              V=$(git log -1 --format=%s)\n              echo \"V=$V\" >> \"$GITHUB_ENV\"\n      - parallel:\n          - uses: actions/checkout@v4\n            with:\n              ref: ${{ github.event.pull_request.head.sha || github.head_ref }}\n",
            0,
        ),
    ];
    let mut failed = Vec::new();
    for (what, src, want) in tests {
        let src = format!("{HEAD}{src}");
        let got = count_script_taint("github-env", &src);
        if got != *want {
            failed.push(format!("{what}: {got} findings of github-env, want {want}\n{src}"));
        }
    }
    assert!(failed.is_empty(), "{}", failed.join("\n"));
}

/// `TestScriptTaintOutputClobbering`: only text that can hold several lines adds a record to $GITHUB_OUTPUT.
#[test]
fn script_taint_output_clobbering() {
    let mk = |script: &str| {
        format!(
            "on: issue_comment\npermissions: {{}}\njobs:\n  j:\n    runs-on: ubuntu-latest\n    steps:\n      - id: gate\n        env:\n          N: ${{{{ github.event.issue.number }}}}\n        run: |\n{}      - if: steps.gate.outputs.approved == 'true'\n        run: echo x\n",
            indent(script)
        )
    };
    let tests: &[(&str, &str, usize)] = &[
        (
            "the body of a pull request",
            "V=$(gh pr view \"$N\" --json body --jq .body)\necho \"body=$V\" >> \"$GITHUB_OUTPUT\"",
            1,
        ),
        (
            "the comments",
            "V=$(gh pr view \"$N\" --json comments --jq '.comments[].body')\necho \"c=$V\" >> \"$GITHUB_OUTPUT\"",
            1,
        ),
        (
            "the files",
            "V=$(gh pr view \"$N\" --json files --jq '.files[].path')\necho \"f=$V\" >> \"$GITHUB_OUTPUT\"",
            1,
        ),
        (
            "the title is one line",
            "V=$(gh pr view \"$N\" --json title --jq .title)\necho \"t=$V\" >> \"$GITHUB_OUTPUT\"",
            0,
        ),
        (
            "the branch is one line",
            "V=$(gh pr view \"$N\" --json headRefName --jq .headRefName)\necho \"b=$V\" >> \"$GITHUB_OUTPUT\"",
            0,
        ),
        (
            "the json of a pull request has one line",
            "V=$(gh pr view \"$N\" --json body,comments)\necho \"b=$V\" >> \"$GITHUB_OUTPUT\"",
            0,
        ),
        (
            "the json of the api has one line",
            "V=$(gh api \"repos/$R/pulls/$N\")\necho \"b=$V\" >> \"$GITHUB_OUTPUT\"",
            0,
        ),
        (
            "the body printed raw by a filter",
            "V=$(gh api \"repos/$R/pulls/$N\" --jq .body)\necho \"b=$V\" >> \"$GITHUB_OUTPUT\"",
            1,
        ),
        (
            "the comments of an issue",
            "V=$(gh issue view \"$N\" --json comments --jq '.comments[].body')\necho \"b=$V\" >> \"$GITHUB_OUTPUT\"",
            1,
        ),
        (
            "the first line of the body",
            "V=$(gh pr view \"$N\" --json body --jq .body | head -n 1)\necho \"b=$V\" >> \"$GITHUB_OUTPUT\"",
            0,
        ),
    ];
    let mut failed = Vec::new();
    for (what, script, want) in tests {
        let src = mk(script);
        let got = count_script_taint("output-clobbering", &src);
        if got != *want {
            failed.push(format!("{what}: {got} findings, want {want}\n{src}"));
        }
    }
    assert!(failed.is_empty(), "{}", failed.join("\n"));
}

/// `TestJQKindsUsers`: for the user objects of GitHub, `.login` is a login, the other text of the person is free
/// text, and the object itself holds both: the strictest of the two.
#[test]
fn jq_kinds_users() {
    use super::script_taint::{KIND_MULTI, KIND_NAME, KIND_PERSON, KIND_TEXT, TaintSource, jq_kinds};
    const LOGIN: u8 = KIND_NAME;
    const PERSON: u8 = KIND_NAME | KIND_PERSON;
    for (filter, want) in [
        (".user.login", LOGIN),
        (".author.login", LOGIN),
        (".committer.login", LOGIN),
        (".assignee.login", LOGIN),
        (".sender.login", LOGIN),
        (".owner.login", LOGIN),
        (".merged_by.login", LOGIN),
        (".closed_by.login", LOGIN),
        (".user.id", LOGIN),
        (".user.type", LOGIN),
        (".user.html_url", LOGIN),
        (".user.name", PERSON),
        (".user.email", PERSON),
        (".user.bio", PERSON),
        (".user.company", PERSON),
        (".user.location", PERSON),
        (".user.blog", PERSON),
        (".user", PERSON),
        (".author", PERSON),
        (".author.name", PERSON),
        (".committer.name", PERSON),
        (".assignee.name", PERSON),
        (".creator.name", PERSON),
        (".actor", PERSON),
        (".owner", PERSON),
        (".merged_by.name", PERSON),
        (".assignees[].login", LOGIN | KIND_MULTI),
        (".assignees[].name", PERSON | KIND_MULTI),
        (".requested_reviewers[].login", LOGIN | KIND_MULTI),
        (".requested_reviewers[].name", PERSON | KIND_MULTI),
        (".user.login, .user.name", PERSON),
        (".user | .name", PERSON),
        (".user.login, .assignee.login", LOGIN),
        (".title", KIND_TEXT),
        (".user.login, .title", LOGIN | KIND_TEXT),
    ] {
        assert_eq!(jq_kinds(filter), want, "jq_kinds({filter:?})");
    }
    for (kinds, name, free) in [
        (KIND_NAME, true, true),
        (KIND_NAME | KIND_PERSON, true, false),
        (KIND_TEXT, false, false),
        (KIND_NAME | KIND_TEXT, false, false),
    ] {
        let src = TaintSource { desc: String::new(), kinds };
        assert_eq!(src.name_only(), name, "name_only({kinds:b})");
        assert_eq!(src.ref_or_login_only(), free, "ref_or_login_only({kinds:b})");
    }
}
