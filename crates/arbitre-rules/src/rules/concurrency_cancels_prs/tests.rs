use super::*;
use crate::rules::triggers_test::{config, lint};

#[test]
fn concurrency_cancels_prs() {
    let jobs = "jobs:\n  t:\n    runs-on: ubuntu-latest\n    steps:\n      - run: echo\n";
    let tests: &[(&str, &str, &[&str])] = &[
        ("constant group", &["on: pull_request\nconcurrency:\n  group: ci\n  cancel-in-progress: true\n", jobs].concat(), &["3"]),
        ("workflow name only", &["on: pull_request\nconcurrency:\n  group: ${{ github.workflow }}\n  cancel-in-progress: true\n", jobs].concat(), &["3"]),
        ("base branch is the same for all", &["on: pull_request\nconcurrency:\n  group: ${{ github.workflow }}-${{ github.base_ref }}\n  cancel-in-progress: true\n", jobs].concat(), &["3"]),
        ("base ref of the event", &["on: pull_request\nconcurrency:\n  group: ${{ github.event.pull_request.base.ref }}\n  cancel-in-progress: true\n", jobs].concat(), &["3"]),
        ("no cancel", &["on: pull_request\nconcurrency:\n  group: ci\n", jobs].concat(), &[]),
        ("cancel false", &["on: pull_request\nconcurrency:\n  group: ci\n  cancel-in-progress: false\n", jobs].concat(), &[]),
        ("github.ref", &["on: pull_request\nconcurrency:\n  group: ${{ github.workflow }}-${{ github.ref }}\n  cancel-in-progress: true\n", jobs].concat(), &[]),
        ("head_ref", &["on: pull_request\nconcurrency:\n  group: ${{ github.workflow }}-${{ github.head_ref }}\n  cancel-in-progress: true\n", jobs].concat(), &[]),
        ("head_ref or run_id", &["on: [pull_request, push]\nconcurrency:\n  group: ${{ github.workflow }}-${{ github.head_ref || github.run_id }}\n  cancel-in-progress: true\n", jobs].concat(), &[]),
        ("pr number only tested", &["on: pull_request\nconcurrency:\n  group: ci-${{ github.event.pull_request.number && 'pr' }}\n  cancel-in-progress: true\n", jobs].concat(), &["3"]),
        ("head_ref only compared", &["on: pull_request\nconcurrency:\n  group: ci-${{ startsWith(github.head_ref, 'dependabot/') }}\n  cancel-in-progress: true\n", jobs].concat(), &["3"]),
        ("head_ref behind a truthy literal", &["on: pull_request\nconcurrency:\n  group: ci-${{ 'all' || github.head_ref }}\n  cancel-in-progress: true\n", jobs].concat(), &["3"]),
        ("head_ref as the value of &&", &["on: pull_request\nconcurrency:\n  group: ci-${{ github.event_name == 'pull_request' && github.head_ref }}\n  cancel-in-progress: true\n", jobs].concat(), &[]),
        ("pr number", &["on: pull_request\nconcurrency:\n  group: pr-${{ github.event.pull_request.number }}\n  cancel-in-progress: true\n", jobs].concat(), &[]),
        ("whole event", &["on: pull_request\nconcurrency:\n  group: ${{ toJSON(github.event) }}\n  cancel-in-progress: true\n", jobs].concat(), &[]),
        ("index access", &["on: pull_request\nconcurrency:\n  group: ${{ github['head_ref'] }}\n  cancel-in-progress: true\n", jobs].concat(), &[]),
        ("format", &["on: pull_request\nconcurrency:\n  group: ${{ format('{0}-{1}', github.workflow, github.head_ref) }}\n  cancel-in-progress: true\n", jobs].concat(), &[]),
        ("case values", &["on: pull_request\nconcurrency:\n  group: ${{ github.workflow }}-${{ case(github.event_name == 'pull_request', github.head_ref, github.ref_name) }}\n  cancel-in-progress: true\n", jobs].concat(), &[]),
        ("case with only tested head_ref", &["on: pull_request\nconcurrency:\n  group: ci-${{ case(github.head_ref == 'x', 'a', 'b') }}\n  cancel-in-progress: true\n", jobs].concat(), &["3"]),
        ("case with a false literal condition", &["on: pull_request\nconcurrency:\n  group: ci-${{ case(false, github.head_ref, 'ci') }}\n  cancel-in-progress: true\n", jobs].concat(), &["3"]),
        ("case with a true literal condition", &["on: pull_request\nconcurrency:\n  group: ci-${{ case(true, 'ci', github.head_ref) }}\n  cancel-in-progress: true\n", jobs].concat(), &["3"]),
        ("case default after a false literal condition", &["on: pull_request\nconcurrency:\n  group: ci-${{ case(false, 'ci', github.head_ref) }}\n  cancel-in-progress: true\n", jobs].concat(), &[]),
        ("github.ref is the base branch for pull_request_target", &["on: pull_request_target\nconcurrency:\n  group: ${{ github.workflow }}-${{ github.ref }}\n  cancel-in-progress: true\n", jobs].concat(), &["3"]),
        ("head_ref for pull_request_target", &["on: pull_request_target\nconcurrency:\n  group: ${{ github.workflow }}-${{ github.head_ref }}\n  cancel-in-progress: true\n", jobs].concat(), &[]),
        ("head_ref is empty for pull_request_review", &["on: pull_request_review\nconcurrency:\n  group: ${{ github.workflow }}-${{ github.head_ref }}\n  cancel-in-progress: true\n", jobs].concat(), &["3"]),
        ("event number for pull_request", &["on: pull_request\nconcurrency:\n  group: pr-${{ github.event.number }}\n  cancel-in-progress: true\n", jobs].concat(), &[]),
        ("event number for pull_request_target", &["on: pull_request_target\nconcurrency:\n  group: pr-${{ github.event.number }}\n  cancel-in-progress: true\n", jobs].concat(), &[]),
        ("event number does not exist for pull_request_review", &["on: pull_request_review\nconcurrency:\n  group: pr-${{ github.event.number }}\n  cancel-in-progress: true\n", jobs].concat(), &["3"]),
        ("event number does not exist for pull_request_review_comment", &["on: pull_request_review_comment\nconcurrency:\n  group: pr-${{ github.event.number }}\n  cancel-in-progress: true\n", jobs].concat(), &["3"]),
        ("pull request number for pull_request_review", &["on: pull_request_review\nconcurrency:\n  group: pr-${{ github.event.pull_request.number }}\n  cancel-in-progress: true\n", jobs].concat(), &[]),
        ("ref for pull_request_review", &["on: pull_request_review\nconcurrency:\n  group: ${{ github.workflow }}-${{ github.ref }}\n  cancel-in-progress: true\n", jobs].concat(), &[]),
        ("mixed idiom is true for pull requests", &["on: [pull_request, push]\nconcurrency:\n  group: ci\n  cancel-in-progress: ${{ github.event_name == 'pull_request' }}\n", jobs].concat(), &["3"]),
        ("mixed idiom with a discriminator", &["on: [pull_request, push]\nconcurrency:\n  group: ${{ github.workflow }}-${{ github.ref }}\n  cancel-in-progress: ${{ github.event_name == 'pull_request' }}\n", jobs].concat(), &[]),
        ("never true for pull requests", &["on: [pull_request, push]\nconcurrency:\n  group: ci\n  cancel-in-progress: ${{ github.event_name != 'pull_request' }}\n", jobs].concat(), &[]),
        ("expression that depends on something unknown is not judged", &["on: pull_request\nconcurrency:\n  group: ci\n  cancel-in-progress: ${{ vars.CANCEL == 'yes' }}\n", jobs].concat(), &[]),
        ("not the default branch", &["on: pull_request\nconcurrency:\n  group: ci\n  cancel-in-progress: ${{ github.ref != 'refs/heads/main' }}\n", jobs].concat(), &["3"]),
        ("only on the default branch", &["on: pull_request\nconcurrency:\n  group: ci\n  cancel-in-progress: ${{ github.ref == 'refs/heads/main' }}\n", jobs].concat(), &[]),
        ("group from env is not judged", &["on: pull_request\nenv:\n  G: x\nconcurrency:\n  group: ${{ env.G }}\n  cancel-in-progress: true\n", jobs].concat(), &[]),
        ("group from vars is not judged", &["on: pull_request\nconcurrency:\n  group: ${{ vars.G }}\n  cancel-in-progress: true\n", jobs].concat(), &[]),
        ("push only", &["on: push\nconcurrency:\n  group: ci\n  cancel-in-progress: true\n", jobs].concat(), &[]),
        ("issue_comment is not a pull request event", &["on: issue_comment\nconcurrency:\n  group: ci\n  cancel-in-progress: true\n", jobs].concat(), &[]),
        ("job level", "on: pull_request\njobs:\n  t:\n    runs-on: ubuntu-latest\n    concurrency:\n      group: ci\n      cancel-in-progress: true\n    steps:\n      - run: echo\n", &["6"]),
        ("job level with discriminator", "on: pull_request\njobs:\n  t:\n    runs-on: ubuntu-latest\n    concurrency:\n      group: ci-${{ github.head_ref }}\n      cancel-in-progress: true\n    steps:\n      - run: echo\n", &[]),
        ("job only for push", "on: [pull_request, push]\njobs:\n  t:\n    if: github.event_name == 'push'\n    runs-on: ubuntu-latest\n    concurrency:\n      group: pages\n      cancel-in-progress: true\n    steps:\n      - run: echo\n", &[]),
        ("job only for issues in a workflow with pull_request_target", "on:\n  pull_request_target:\n  issues:\njobs:\n  t:\n    if: github.event_name == 'issues'\n    runs-on: ubuntu-latest\n    concurrency:\n      group: x\n      cancel-in-progress: true\n    steps:\n      - run: echo\n", &[]),
        ("job for pull requests is still reported", "on: [pull_request, push]\njobs:\n  t:\n    if: github.event_name == 'pull_request'\n    runs-on: ubuntu-latest\n    concurrency:\n      group: x\n      cancel-in-progress: true\n    steps:\n      - run: echo\n", &["7"]),
        ("job with an unknown condition is still reported", "on: pull_request\njobs:\n  t:\n    if: vars.X == 'y'\n    runs-on: ubuntu-latest\n    concurrency:\n      group: x\n      cancel-in-progress: true\n    steps:\n      - run: echo\n", &["7"]),
        ("workflow group, every job excludes pull requests", "on: [pull_request, push]\nconcurrency:\n  group: ci\n  cancel-in-progress: true\njobs:\n  t:\n    if: github.event_name != 'pull_request'\n    runs-on: ubuntu-latest\n    steps:\n      - run: echo\n", &[]),
        ("workflow group, one job runs for pull requests", "on: [pull_request, push]\nconcurrency:\n  group: ci\n  cancel-in-progress: true\njobs:\n  t:\n    if: github.event_name != 'pull_request'\n    runs-on: ubuntu-latest\n    steps:\n      - run: echo\n  u:\n    runs-on: ubuntu-latest\n    steps:\n      - run: echo\n", &["3"]),
        ("review id chain for pull_request_review", &["on: [issues, pull_request_review]\nconcurrency:\n  group: t-${{ github.event.comment.id || github.event.issue.number || github.event.review.id }}\n  cancel-in-progress: true\n", jobs].concat(), &[]),
        ("review id is not a discriminator of pull_request", &["on: pull_request\nconcurrency:\n  group: t-${{ github.event.review.id }}\n  cancel-in-progress: true\n", jobs].concat(), &["3"]),
        ("comment id for pull_request_review_comment", &["on: pull_request_review_comment\nconcurrency:\n  group: t-${{ github.event.comment.id }}\n  cancel-in-progress: true\n", jobs].concat(), &[]),
        ("short form has no cancel", &["on: pull_request\nconcurrency: ci\n", jobs].concat(), &[]),
        ("syntax error in group is not judged", &["on: pull_request\nconcurrency:\n  group: ${{ github. }}\n  cancel-in-progress: true\n", jobs].concat(), &[]),
    ];
    for (what, src, want) in tests {
        let errs = lint(&[&FACTORY], Some(config("rules:\n  concurrency-cancels-prs: error\n")), src);
        let mut got: Vec<String> = errs.iter().map(|e| e.line.to_string()).collect();
        got.sort();
        assert_eq!(got, *want, "{what}");
    }
}
