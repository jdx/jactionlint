use super::*;
use crate::rules::concurrency_cancels_release::FACTORY as CANCELS_RELEASE;
use crate::rules::triggers_test::{config, lint, lint_path, rule_config};

const BATCH_A_JOB: &str = "    runs-on: ubuntu-latest\n    steps:\n      - run: echo\n";

#[test]
fn concurrency_limits() {
    let job = &["jobs:\n  a:\n", BATCH_A_JOB].concat();
    let tests: &[(&str, &str, &[usize])] = &[
        ("missing", &["name: x\non: push\n", job].concat(), &[2]),
        ("missing with quoted on", &["\"on\": push\n", job].concat(), &[1]),
        ("cancel", &["on: push\nconcurrency:\n  group: g\n  cancel-in-progress: true\n", job].concat(), &[]),
        (
            "cancel by expression",
            &[
                "on: push\nconcurrency:\n  group: g\n  cancel-in-progress: ${{ github.ref != 'refs/heads/main' }}\n",
                job,
            ]
            .concat(),
            &[],
        ),
        (
            "explicitly not cancelling is a choice",
            &["on: push\nconcurrency:\n  group: g\n  cancel-in-progress: false\n", job].concat(),
            &[],
        ),
        ("mapping without cancel is not reported", &["on: push\nconcurrency:\n  group: g\n", job].concat(), &[]),
        ("bare group name", &["on: push\nconcurrency: g\n", job].concat(), &[2]),
        ("queue", &["on: push\nconcurrency:\n  group: g\n  queue: max\n", job].concat(), &[]),
        ("only workflow_call", &["on: workflow_call\n", job].concat(), &[]),
        ("workflow_call and push", &["on:\n  workflow_call:\n  push:\n", job].concat(), &[1]),
        ("every job is limited", &["on: push\njobs:\n  a:\n    concurrency: g\n", BATCH_A_JOB].concat(), &[]),
        (
            "one job is not limited",
            &["on: push\njobs:\n  a:\n    concurrency:\n      group: g\n", BATCH_A_JOB, "  b:\n", BATCH_A_JOB].concat(),
            &[1],
        ),
        (
            "only reusable workflow calls are limited by the caller",
            "on: push\njobs:\n  a:\n    uses: octo/repo/.github/workflows/w.yaml@v1\n",
            &[1],
        ),
        (
            "reusable workflow calls with a workflow limit",
            "on: push\nconcurrency:\n  group: g\n  cancel-in-progress: true\njobs:\n  a:\n    uses: octo/repo/.github/workflows/w.yaml@v1\n",
            &[],
        ),
        ("cron only", &["on:\n  schedule:\n    - cron: '0 6 * * 1'\n", job].concat(), &[]),
        (
            "cron and manual only",
            &["on:\n  schedule:\n    - cron: '0 6 * * 1'\n  workflow_dispatch:\n", job].concat(),
            &[],
        ),
        ("manual only", &["on: workflow_dispatch\n", job].concat(), &[]),
        (
            "bare group on cron only",
            &["on:\n  schedule:\n    - cron: '0 6 * * 1'\nconcurrency: g\n", job].concat(),
            &[],
        ),
        ("bare group on manual only", &["on: workflow_dispatch\nconcurrency: g\n", job].concat(), &[]),
        (
            "bare group on cron and push",
            &["on:\n  schedule:\n    - cron: '0 6 * * 1'\n  push:\nconcurrency: g\n", job].concat(),
            &[5],
        ),
        ("cron and push", &["on:\n  schedule:\n    - cron: '0 6 * * 1'\n  push:\n", job].concat(), &[1]),
        (
            "a reusable workflow itself",
            "on: workflow_call\njobs:\n  a:\n    uses: octo/repo/.github/workflows/w.yaml@v1\n",
            &[],
        ),
    ];
    for (what, src, want) in tests {
        let got: Vec<usize> = lint(&[&FACTORY], Some(rule_config(&[ID])), src).iter().map(|e| e.line).collect();
        assert_eq!(got, *want, "{what}");
    }
}

#[test]
fn paths_without_names_or_concurrency_for_copilot() {
    let src = "on:\n  push:\n  workflow_dispatch:\njobs:\n  copilot-setup-steps:\n    runs-on: ubuntu-latest\n    steps:\n      - run: echo\n";
    for path in ["copilot-setup-steps.yml", ".github/workflows/copilot-setup-steps.yaml"] {
        assert!(lint_path(&[&FACTORY], Some(config("profile: pedantic\n")), path, src).is_empty(), "{path}");
    }
    assert_eq!(lint_path(&[&FACTORY], Some(config("profile: pedantic\n")), "other.yml", src).len(), 1);
}

/// concurrency-limits and concurrency-cancels-release must not contradict each other: the block that the first
/// recommends must not be reported by the second (the packslip site.yml deployment of the bug bash).
#[test]
fn agrees_with_cancels_release() {
    let cfg = || Some(config("profile: default\n"));
    let deploy = "jobs:\n  deploy:\n    runs-on: ubuntu-latest\n    environment: github-pages\n    steps:\n      - run: echo deploy\n";
    let tests: &[(&str, &str, bool)] = &[
        ("a deployment with an environment", &["on:\n  push:\n    branches: [main]\n", deploy].concat(), false),
        (
            "an environment chosen by an expression",
            "on: push\njobs:\n  deploy:\n    runs-on: ubuntu-latest\n    environment: ${{ github.ref_name == 'main' && 'prod' || '' }}\n    steps:\n      - run: echo deploy\n",
            false,
        ),
        (
            "a release event",
            "on:\n  release:\n    types: [published]\njobs:\n  a:\n    runs-on: ubuntu-latest\n    steps:\n      - run: echo\n",
            false,
        ),
        (
            "pushed tags",
            "on:\n  push:\n    tags: ['v*']\njobs:\n  a:\n    runs-on: ubuntu-latest\n    steps:\n      - run: echo\n",
            false,
        ),
        (
            "a publishing command",
            "on: push\njobs:\n  a:\n    runs-on: ubuntu-latest\n    steps:\n      - run: npm publish\n",
            false,
        ),
        (
            "tags that no pattern lets through",
            "on:\n  push:\n    tags: ['!**']\njobs:\n  a:\n    runs-on: ubuntu-latest\n    steps:\n      - run: echo\n",
            true,
        ),
        (
            "a Docker image pushed for the branch of the filter",
            "on:\n  push:\n    branches: [main]\njobs:\n  a:\n    runs-on: ubuntu-latest\n    steps:\n      - uses: docker/build-push-action@v6\n        with:\n          push: ${{ github.ref == 'refs/heads/main' }}\n",
            false,
        ),
        (
            "a Docker image pushed for the tags of a push without filters",
            "on: push\njobs:\n  a:\n    runs-on: ubuntu-latest\n    steps:\n      - uses: docker/build-push-action@v6\n        with:\n          push: ${{ github.ref_type == 'tag' }}\n",
            false,
        ),
        (
            "a Docker image pushed for tags when only branches are pushed",
            "on:\n  push:\n    branches-ignore: [wip]\njobs:\n  a:\n    runs-on: ubuntu-latest\n    steps:\n      - uses: docker/build-push-action@v6\n        with:\n          push: ${{ github.ref_type == 'tag' }}\n",
            true,
        ),
        (
            "a Docker image pushed for the tags of a tags-ignore filter beside a branches filter",
            "on:\n  push:\n    branches: [main]\n    tags-ignore: [wip]\njobs:\n  a:\n    runs-on: ubuntu-latest\n    steps:\n      - uses: docker/build-push-action@v6\n        with:\n          push: ${{ github.ref_type == 'tag' }}\n",
            false,
        ),
        (
            "a Docker image pushed for tags when only the branches of a filter are pushed",
            "on:\n  push:\n    branches: [main]\njobs:\n  a:\n    runs-on: ubuntu-latest\n    steps:\n      - uses: docker/build-push-action@v6\n        with:\n          push: ${{ github.ref_type == 'tag' }}\n",
            true,
        ),
        (
            "a Docker image exported to a registry",
            "on:\n  push:\n    branches: [main]\njobs:\n  a:\n    runs-on: ubuntu-latest\n    steps:\n      - uses: docker/build-push-action@v6\n        with:\n          outputs: type=image,name=ghcr.io/o/app,push=true\n",
            false,
        ),
        (
            "a Docker image pushed by an expression with commas in outputs",
            "on:\n  push:\n    branches: [main]\njobs:\n  a:\n    runs-on: ubuntu-latest\n    steps:\n      - uses: docker/build-push-action@v6\n        with:\n          outputs: type=image,push=${{ startsWith(github.ref, 'refs/heads/') }}\n",
            false,
        ),
        (
            "a Docker image exported locally",
            "on:\n  push:\n    branches: [main]\njobs:\n  a:\n    runs-on: ubuntu-latest\n    steps:\n      - uses: docker/build-push-action@v6\n        with:\n          outputs: type=docker\n",
            true,
        ),
        (
            "a Docker image that is not pushed",
            "on:\n  push:\n    branches: [main]\njobs:\n  a:\n    runs-on: ubuntu-latest\n    steps:\n      - uses: docker/build-push-action@v6\n        with:\n          push: false\n",
            true,
        ),
        (
            "a test workflow",
            "on: push\njobs:\n  a:\n    runs-on: ubuntu-latest\n    steps:\n      - run: echo test\n",
            true,
        ),
    ];
    let rules = [&FACTORY, &CANCELS_RELEASE];
    for (what, src, cancels) in tests {
        let errs: Vec<_> = lint(&rules, cfg(), src).into_iter().filter(|e| e.id == ID).collect();
        assert_eq!(errs.len(), 1, "{what}: {errs:?}");
        let msg = &errs[0].message;
        assert_eq!(msg.contains("cancel-in-progress: true"), *cancels, "{what}: {msg}");
        if !cancels {
            assert!(msg.contains("cancel-in-progress: false"), "{what}: {msg}");
            assert!(errs[0].fix.is_none(), "{what}");
        }
        // The recommended block, applied, is not reported by the other rule
        let block = format!("concurrency:\n  group: g\n  cancel-in-progress: {cancels}\n");
        let fixed = src.replacen("jobs:\n", &format!("{block}jobs:\n"), 1);
        assert!(lint(&rules, cfg(), &fixed).is_empty(), "{what}: after following the advice");
    }
    // The bare form serializes the runs, which is what a release workflow wants
    let src = "on:\n  release:\n    types: [published]\nconcurrency: release\njobs:\n  a:\n    runs-on: ubuntu-latest\n    steps:\n      - run: echo\n";
    assert!(lint(&rules, cfg(), src).iter().all(|e| e.id != ID));
}

#[test]
fn advice_for_release_called_from_another_workflow() {
    // The caller of a reusable workflow decides github.event_name, so a job that publishes for the release event
    // counts as a release job in a workflow which is also called
    let src = "on:\n  workflow_call:\n  push:\njobs:\n  a:\n    if: github.event_name == 'release'\n    runs-on: ubuntu-latest\n    steps:\n      - run: cargo publish\n";
    let errs = lint(&[&FACTORY], Some(rule_config(&[ID])), src);
    let msg = &errs.iter().find(|e| e.id == ID).unwrap().message;
    assert!(msg.contains("cancel-in-progress: false") && msg.contains("queue: max"), "{msg}");
}

/// The advice for a scheduled or manual workflow names a group that no job uses. GitHub compares the names of groups
/// ignoring case, so a job group that differs only in case is taken too.
#[test]
fn scheduled_advice_skips_job_groups_in_any_case() {
    let src = "on: workflow_dispatch\njobs:\n  a:\n    concurrency: ${{ github.workflow }}\n    runs-on: ubuntu-latest\n    steps:\n      - run: echo\n  b:\n    concurrency: ${{ GitHub.Workflow }}-WORKFLOW\n    runs-on: ubuntu-latest\n    steps:\n      - run: echo\n  c:\n    runs-on: ubuntu-latest\n    steps:\n      - run: echo\n";
    let errs = lint(&[&FACTORY], Some(config("profile: pedantic\n")), src);
    let msg = &errs.iter().find(|e| e.id == ID).unwrap().message;
    assert!(msg.contains("such as \"${{ github.workflow }}-workflow-workflow\""), "{msg}");
}

/// `${{ github.workflow }}` is the name of the workflow, so the advice does not name it when a job group is that name
/// as a literal in any case. Without a job group of that name the advice is the usual one.
#[test]
fn scheduled_advice_skips_job_groups_of_the_workflow_name() {
    let tail = "    runs-on: ubuntu-latest\n    steps:\n      - run: echo\n  b:\n    runs-on: ubuntu-latest\n    steps:\n      - run: echo\n";
    for (what, head, want) in [
        (
            "literal name",
            "name: Deploy\non: workflow_dispatch\njobs:\n  a:\n    concurrency: deploy\n",
            "${{ github.workflow }}-workflow",
        ),
        (
            "literal with the expression",
            "name: Deploy\non: workflow_dispatch\njobs:\n  a:\n    concurrency: DEPLOY-workflow\n",
            "${{ github.workflow }}",
        ),
        (
            "expression and literal",
            "name: Deploy\non: workflow_dispatch\njobs:\n  a:\n    concurrency: deploy\n  c:\n    concurrency: ${{ github.workflow }}-workflow\n",
            "${{ github.workflow }}-workflow-workflow",
        ),
        (
            "another name",
            "name: Deploy\non: workflow_dispatch\njobs:\n  a:\n    concurrency: deploy-prod\n",
            "${{ github.workflow }}",
        ),
        ("no name", "on: workflow_dispatch\njobs:\n  a:\n    concurrency: deploy\n", "${{ github.workflow }}"),
    ] {
        let src = format!("{head}{tail}");
        let errs = lint(&[&FACTORY], Some(config("profile: pedantic\n")), &src);
        let msg = &errs.iter().find(|e| e.id == ID).unwrap().message;
        assert!(msg.contains(&format!("such as \"{want}\"")), "{what}: {msg}");
    }
}

/// A job group that is the suggested one written with other spacing is the same group: the expressions are compared
/// by their syntax trees.
#[test]
fn pull_request_advice_skips_job_groups_with_other_spacing() {
    let src = "on: pull_request\njobs:\n  a:\n    concurrency:\n      group: ${{github.workflow}}-${{github.event.pull_request.number||github.ref}}\n    runs-on: ubuntu-latest\n    steps:\n      - run: echo\n  b:\n    runs-on: ubuntu-latest\n    steps:\n      - run: echo\n";
    let errs = lint(&[&FACTORY], Some(rule_config(&[ID])), src);
    let msg = &errs.iter().find(|e| e.id == ID).unwrap().message;
    assert!(
        msg.contains(
            "such as \"${{ github.workflow }}-${{ github.event.pull_request.number || github.ref }}-workflow\""
        ),
        "{msg}"
    );
}

/// A job group that reads a property with an index of a string literal is the group that reads it with a dot.
#[test]
fn scheduled_advice_skips_job_groups_with_index_access() {
    let src = "on: workflow_dispatch\njobs:\n  a:\n    concurrency: ${{ github['workflow'] }}\n    runs-on: ubuntu-latest\n    steps:\n      - run: echo\n  b:\n    runs-on: ubuntu-latest\n    steps:\n      - run: echo\n";
    let errs = lint(&[&FACTORY], Some(config("profile: pedantic\n")), src);
    let msg = &errs.iter().find(|e| e.id == ID).unwrap().message;
    assert!(msg.contains("such as \"${{ github.workflow }}-workflow\""), "{msg}");
}

/// The group that the advice for pull requests names is not one that a job already uses: the job would wait for its
/// own workflow run.
#[test]
fn pull_request_advice_skips_job_groups() {
    let src = "on: pull_request\njobs:\n  a:\n    concurrency:\n      group: ${{github.workflow}}-${{ github.event.pull_request.number || github.ref }}\n    runs-on: ubuntu-latest\n    steps:\n      - run: echo\n  b:\n    runs-on: ubuntu-latest\n    steps:\n      - run: echo\n";
    let errs = lint(&[&FACTORY], Some(rule_config(&[ID])), src);
    let msg = &errs.iter().find(|e| e.id == ID).unwrap().message;
    assert!(
        msg.contains(
            "such as \"${{ github.workflow }}-${{ github.event.pull_request.number || github.ref }}-workflow\""
        ),
        "{msg}"
    );
    // Without a job group the advice names the usual group
    let src = src.replace(
        "    concurrency:\n      group: ${{github.workflow}}-${{ github.event.pull_request.number || github.ref }}\n",
        "",
    );
    let errs = lint(&[&FACTORY], Some(rule_config(&[ID])), &src);
    let msg = &errs.iter().find(|e| e.id == ID).unwrap().message;
    assert!(
        msg.contains("such as \"${{ github.workflow }}-${{ github.event.pull_request.number || github.ref }}\","),
        "{msg}"
    );
}
