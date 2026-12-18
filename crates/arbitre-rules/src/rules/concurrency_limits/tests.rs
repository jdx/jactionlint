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

/// `TestConcurrencyLimitsScheduledPedantic`: a workflow that only a schedule or a manual run starts is reported with
/// the option pedantic only, with advice that never cancels a run.
#[test]
fn scheduled_pedantic() {
    let cron = "on:\n  schedule:\n    - cron: '0 6 * * 1'\n";
    let job = &["jobs:\n  a:\n", BATCH_A_JOB].concat();
    let reusable = "jobs:\n  a:\n    uses: octo/repo/.github/workflows/w.yaml@v1\n";
    let deploy =
        "jobs:\n  a:\n    runs-on: ubuntu-latest\n    environment: production\n    steps:\n      - run: echo deploy\n";
    let c = |parts: &[&str]| parts.concat();
    // what, source, path, lines reported by default, lines reported with pedantic
    type Case<'a> = (&'a str, String, &'a str, Vec<usize>, Vec<usize>);
    let tests: Vec<Case> = vec![
        ("cron only", c(&[cron, job]), "", vec![], vec![1]),
        ("manual only", c(&["on: workflow_dispatch\n", job]), "", vec![], vec![1]),
        ("cron and manual", c(&[cron, "  workflow_dispatch:\n", job]), "", vec![], vec![1]),
        (
            "manual with inputs",
            c(&["on:\n  workflow_dispatch:\n    inputs:\n      env:\n        type: string\n", job]),
            "",
            vec![],
            vec![1],
        ),
        ("bare group on cron", c(&[cron, "concurrency: g\n", job]), "", vec![], vec![4]),
        ("bare group on manual only", c(&["on: workflow_dispatch\nconcurrency: g\n", job]), "", vec![], vec![2]),
        ("mapping with a group", c(&[cron, "concurrency:\n  group: g\n", job]), "", vec![], vec![]),
        (
            "mapping that cancels",
            c(&[cron, "concurrency:\n  group: g\n  cancel-in-progress: true\n", job]),
            "",
            vec![],
            vec![],
        ),
        (
            "mapping that does not cancel",
            c(&[cron, "concurrency:\n  group: g\n  cancel-in-progress: false\n", job]),
            "",
            vec![],
            vec![],
        ),
        ("every job is limited", c(&[cron, "jobs:\n  a:\n    concurrency: g\n", BATCH_A_JOB]), "", vec![], vec![]),
        (
            "one job is not limited",
            c(&[cron, "jobs:\n  a:\n    concurrency:\n      group: g\n", BATCH_A_JOB, "  b:\n", BATCH_A_JOB]),
            "",
            vec![],
            vec![1],
        ),
        (
            "a schedule that deploys has a bare group on purpose",
            c(&[cron, "concurrency: g\n", deploy]),
            "",
            vec![],
            vec![],
        ),
        ("calls a reusable workflow", c(&[cron, reusable]), "", vec![], vec![1]),
        ("a reusable workflow itself", c(&["on: workflow_call\n", reusable]), "", vec![], vec![]),
        ("a schedule and a push is a regular finding", c(&[cron, "  push:\n", job]), "", vec![1], vec![1]),
        (
            "copilot setup steps",
            c(&["on: workflow_dispatch\n", job]),
            ".github/workflows/copilot-setup-steps.yml",
            vec![],
            vec![],
        ),
    ];
    let regular = "profile: default\nrules:\n  concurrency-limits: error\n";
    let option = "profile: default\nrules:\n  concurrency-limits:\n    level: error\n    pedantic: true\n";
    let profile = "profile: pedantic\nrules:\n  concurrency-limits: error\n";
    let off = "profile: pedantic\nrules:\n  concurrency-limits:\n    level: error\n    pedantic: false\n";
    for (what, src, path, regular_lines, lines) in &tests {
        let path = if path.is_empty() { "ci.yaml" } else { path };
        for (cfg, want) in [(regular, regular_lines), (option, lines), (profile, lines), (off, regular_lines)] {
            let errs = lint_path(&[&FACTORY], Some(config(cfg)), path, src);
            assert_eq!(&crate::rules::triggers_test::lines(&errs, ID), want, "{what} with {cfg:?}");
        }
    }
}

/// `TestConcurrencyLimitsScheduledAdvice`: the advice for a workflow that a schedule or a person starts never
/// suggests to cancel runs, and no fix is offered: the group is the choice of the author, and a cancelled scheduled
/// run can lose work.
#[test]
fn scheduled_advice() {
    let cfg = "profile: default\nrules:\n  concurrency-limits:\n    level: error\n    pedantic: true\n";
    let job = &["jobs:\n  a:\n", BATCH_A_JOB].concat();
    let reusable = "jobs:\n  a:\n    uses: octo/repo/.github/workflows/w.yaml@v1\n";
    let msg = |src: &str| -> arbitre_core::Error {
        let errs = lint_path(&[&FACTORY], Some(config(cfg)), "ci.yaml", src);
        let errs: Vec<_> = errs.into_iter().filter(|e| e.id == ID).collect();
        assert_eq!(errs.len(), 1, "want one finding, got {errs:?}");
        errs.into_iter().next().unwrap()
    };

    let e = msg(&["on:\n  schedule:\n    - cron: '0 6 * * 1'\n", job].concat());
    for want in
        ["${{ github.workflow }}", "a new run waits for the running one", "do not add \"cancel-in-progress: true\""]
    {
        assert!(e.message.contains(want), "message lacks {want:?}: {}", e.message);
    }
    assert!(!e.message.contains("pull request"), "advice for a pull request where there is none: {}", e.message);
    // Only one run can be pending: a newer pending run replaces the older one, so an occurrence can be skipped
    for want in ["replaces the older one that is waiting", "\"queue: max\"", "every occurrence"] {
        assert!(e.message.contains(want), "message lacks {want:?}: {}", e.message);
    }
    assert!(e.fix.is_none() && e.no_fix.is_none(), "a fix is offered: {:?}", e.fix);

    let e = msg(&["on:\n  workflow_dispatch:\n    inputs:\n      env:\n        type: string\n", job].concat());
    assert!(e.message.contains("add them to the group") && e.message.contains("\"queue: max\""), "{}", e.message);

    // The called workflows see the name of the caller in github.workflow, so the group of the caller has its own part
    let e = msg(&["on: workflow_dispatch\n", reusable].concat());
    assert!(
        e.message.contains("${{ github.workflow }}-caller") && e.message.contains("cancelled at once"),
        "no advice on the group of a caller: {}",
        e.message
    );

    // A group is shared by the workflow and its jobs, and one run holds it: the group that is suggested must not be
    // one that a job already uses
    let job_group =
        |group: &str| format!("jobs:\n  a:\n    concurrency:\n      group: {group}\n{BATCH_A_JOB}  b:\n{BATCH_A_JOB}");
    let cron = "on:\n  schedule:\n    - cron: '0 6 * * 1'\n";
    for (group, want) in [
        ("${{ github.workflow }}", "such as \"${{ github.workflow }}-workflow\""),
        ("${{github.workflow}}", "such as \"${{ github.workflow }}-workflow\""),
        ("other-${{ github.workflow }}", "such as \"${{ github.workflow }}\""),
    ] {
        let e = msg(&format!("{cron}{}", job_group(group)));
        assert!(e.message.contains(want), "{group}: {}", e.message);
    }
    let e = msg(&format!(
        "{cron}jobs:\n  a:\n    concurrency: ${{{{ github.workflow }}}}\n{BATCH_A_JOB}  b:\n    concurrency:\n      group: ${{{{ github.workflow }}}}-workflow\n{BATCH_A_JOB}  c:\n{BATCH_A_JOB}"
    ));
    assert!(
        e.message.contains("such as \"${{ github.workflow }}-workflow-workflow\""),
        "the second choice is used by a job too: {}",
        e.message
    );

    let e = msg(&["on: workflow_dispatch\nconcurrency: g\n", job].concat());
    assert!(
        e.message.contains("cancel-in-progress: false") && !e.message.contains("cancel-in-progress: true"),
        "a bare group on a schedule is asked to say that it does not cancel: {}",
        e.message
    );
}

/// A caller that only delegates to local reusable workflows which declare a top-level `concurrency:` is limited
/// already, and needs none of its own. A callee without one, or one that cannot be read, still gets the finding.
#[test]
fn caller_of_reusable_workflows_with_concurrency() {
    let dir = std::env::temp_dir().join(format!("arbitre-concurrency-limits-{}", std::process::id()));
    let wf = dir.join(".github/workflows");
    std::fs::create_dir_all(&wf).unwrap();
    let limited = "on: workflow_call\nconcurrency:\n  group: gc\njobs:\n  a:\n    runs-on: ubuntu-latest\n    steps:\n      - run: echo\n";
    let unlimited = "on: workflow_call\njobs:\n  a:\n    runs-on: ubuntu-latest\n    steps:\n      - run: echo\n";
    std::fs::write(wf.join("limited.yml"), limited).unwrap();
    std::fs::write(wf.join("unlimited.yml"), unlimited).unwrap();
    let root = dir.to_str().unwrap().to_string();
    let run = |src: &str| -> Vec<usize> {
        let (Some(w), _) = arbitre_workflow::parse(src) else { panic!("invalid source") };
        let mut r = RuleConcurrencyLimits::new("ci.yaml", src.as_bytes());
        r.local_workflows = Some(Arc::new(LocalReusableWorkflowCache::new(&root, &root, None)));
        r.base.set_config(Arc::new(rule_config(&[ID])));
        let mut v = crate::pass::Visitor::new();
        v.add_pass(&mut r);
        v.visit(&w).unwrap();
        r.base.take_errs().iter().map(|e| e.line).collect()
    };
    let call = |path: &str| format!("on: push\njobs:\n  a:\n    uses: ./.github/workflows/{path}\n");
    assert_eq!(run(&call("limited.yml")), Vec::<usize>::new(), "callee with concurrency");
    assert_eq!(run(&call("unlimited.yml")), vec![1], "callee without concurrency");
    assert_eq!(run(&call("missing.yml")), vec![1], "callee that cannot be read");
    let mixed = format!("{}  b:\n    runs-on: ubuntu-latest\n    steps:\n      - run: echo\n", call("limited.yml"));
    assert_eq!(run(&mixed), vec![1], "a job that is not limited");
    let _ = std::fs::remove_dir_all(&dir);
}

/// An explicit null `concurrency:` of the callee sets nothing, and a callee outside the repository is not read.
#[test]
fn callee_null_concurrency_and_escaping_path() {
    let dir = std::env::temp_dir().join(format!("arbitre-concurrency-null-{}", std::process::id()));
    let wf = dir.join(".github/workflows");
    std::fs::create_dir_all(&wf).unwrap();
    let callee = |c: &str| {
        format!("on: workflow_call\n{c}jobs:\n  a:\n    runs-on: ubuntu-latest\n    steps:\n      - run: echo\n")
    };
    std::fs::write(wf.join("null.yml"), callee("concurrency:\n")).unwrap();
    std::fs::write(wf.join("quoted.yml"), callee("concurrency: 'null'\n")).unwrap();
    let root = dir.to_str().unwrap().to_string();
    let cache = LocalReusableWorkflowCache::new(&root, &root, None);
    for (name, want) in [("null.yml", false), ("quoted.yml", true)] {
        let m = cache.find_metadata(&format!("./.github/workflows/{name}")).unwrap().unwrap();
        assert_eq!(m.has_concurrency, want, "{name}");
    }
    assert!(!cache.local_spec_in_repository("./../outside.yml"));
    assert!(cache.local_spec_in_repository("./.github/workflows/null.yml"));
    let _ = std::fs::remove_dir_all(&dir);
}

/// The metadata of a callee that is linted in the run (from its syntax tree) is the one that is read from the file.
#[test]
fn callee_concurrency_agrees_between_producers() {
    let dir = std::env::temp_dir().join(format!("arbitre-concurrency-agree-{}", std::process::id()));
    std::fs::create_dir_all(&dir).unwrap();
    let root = dir.to_str().unwrap().to_string();
    let cache = LocalReusableWorkflowCache::new(&root, &root, None);
    for (i, (c, want)) in [
        ("concurrency:\n", false),
        ("concurrency: ~\n", false),
        ("concurrency: 'null'\n", true),
        ("concurrency: !!str null\n", true),
        ("concurrency: |-\n  null\n", true),
        ("concurrency:\n  group: g\n", true),
    ]
    .into_iter()
    .enumerate()
    {
        let src =
            format!("on: workflow_call\n{c}jobs:\n  a:\n    runs-on: ubuntu-latest\n    steps:\n      - run: echo\n");
        let from_file = crate::support::reusable_workflow::parse_reusable_workflow_metadata(src.as_bytes())
            .unwrap()
            .has_concurrency;
        let (Some(w), _) = arbitre_workflow::parse(&src) else { panic!() };
        let ev = w.find_workflow_call_event().unwrap();
        cache.write_workflow_call_event_from_workflow(dir.join(format!("w{i}.yml")).to_str().unwrap(), ev, Some(&w));
        let from_ast = cache.find_metadata(&format!("./w{i}.yml")).ok().flatten().map(|m| m.has_concurrency);
        assert_eq!(from_file, want, "{c:?}");
        assert_eq!(from_ast, Some(want), "{c:?}: ast");
    }
    let _ = std::fs::remove_dir_all(&dir);
}

/// A link in the repository that leads outside of it is not followed to read a callee.
#[cfg(unix)]
#[test]
fn callee_symlink_out_of_repository_is_not_read() {
    let base = std::env::temp_dir().join(format!("arbitre-concurrency-link-{}", std::process::id()));
    let repo = base.join("repo");
    let wf = repo.join(".github/workflows");
    std::fs::create_dir_all(&wf).unwrap();
    std::fs::write(base.join("outside.yml"), "on: workflow_call\nconcurrency: g\njobs: {}\n").unwrap();
    std::fs::write(wf.join("inside.yml"), "on: workflow_call\njobs: {}\n").unwrap();
    std::os::unix::fs::symlink(base.join("outside.yml"), wf.join("link.yml")).unwrap();
    let root = repo.to_str().unwrap().to_string();
    let cache = LocalReusableWorkflowCache::new(&root, &root, None);
    assert!(cache.local_spec_in_repository("./.github/workflows/inside.yml"));
    assert!(!cache.local_spec_in_repository("./.github/workflows/link.yml"));
    let _ = std::fs::remove_dir_all(&base);
}
