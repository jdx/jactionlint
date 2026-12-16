//! The tests of internal/runner/run_test.go that run steps, but `TestGoldenTranscripts`: the workspace copy and
//! --in-place, --sandbox=off, the lint before a run, the refusal to run without the sandbox and the jobs of another
//! OS. They run the binary, because the sandbox starts it again as its helper, and are skipped where v2 skips them.
#![cfg(unix)]
// `jactionlint run`, through the binary, which needs both features
#![cfg(all(feature = "run", feature = "http"))]

mod common;

use jactionlint_runner::cli::{EXIT_ERROR, EXIT_USAGE};

use common::run::{TempDir, action_repo, cannot_run_steps, home_repo};

/// `TestWorkspaceCopyAndInPlace`.
#[test]
fn workspace_copy_and_in_place() {
    if let Some(why) = cannot_run_steps() {
        eprintln!("skipped: {why}");
        return;
    }
    let Some(r) = home_repo(
        "on: push\njobs:\n  j:\n    runs-on: self-hosted\n    steps:\n      - run: echo changed > tracked.txt && echo new > created.txt\n",
    ) else {
        return;
    };
    let (code, out, err) = r.run_in(&["w", "--no-lint"]);
    assert_eq!(code, 0, "{out}\n{err}");
    let tracked = || std::fs::read_to_string(r.dir.join("tracked.txt")).unwrap();
    assert_eq!(tracked(), "original\n", "the checkout was changed");
    assert!(!r.dir.join("created.txt").exists(), "a file leaked into the checkout");
    let run_dir = r.dir.join(".jactionlint/run");
    let entries =
        || std::fs::read_dir(&run_dir).unwrap().filter_map(|e| e.ok()).map(|e| e.file_name()).collect::<Vec<_>>();
    assert!(entries().is_empty(), "the run directory was not removed: {:?}", entries());
    // --in-place works on the checkout itself
    let (code, out, err) = r.run_in(&["w", "--no-lint", "--in-place"]);
    assert_eq!(code, 0, "{out}\n{err}");
    assert_eq!(tracked(), "changed\n", "--in-place did not change the checkout");
    // --keep leaves the run directory
    let (code, out, err) = r.run_in(&["w", "--no-lint", "--keep"]);
    assert_eq!(code, 0, "{out}\n{err}");
    assert_eq!(entries().len(), 1, "--keep: {:?}", entries());
}

/// `TestSandboxOffAndNet`.
#[test]
fn sandbox_off_and_net() {
    let Some(mut r) = home_repo(
        "on: push\njobs:\n  j:\n    runs-on: self-hosted\n    steps:\n      - run: |\n          if echo x > \"$GITHUB_WORKSPACE/../../outside\"; then echo write-outside-allowed; fi\n",
    ) else {
        return;
    };
    let state = TempDir::new();
    r.state = state.path().to_path_buf();
    let (code, out, err) = r.run_in(&["w", "--no-lint", "--sandbox=off"]);
    assert!(
        code == 0 && out.contains("running without the sandbox") && out.contains("write-outside-allowed"),
        "--sandbox=off: code {code}\n{out}\n{err}"
    );
    if let Some(why) = cannot_run_steps() {
        eprintln!("skipped: {why}");
        return;
    }
    // with the sandbox the same write is denied
    let (_, out, _) = r.run_in(&["w", "--no-lint"]);
    assert!(!out.contains("write-outside-allowed"), "the sandbox allowed a write outside the workspace:\n{out}");
    let (code, _, err) = r.run_in(&["w", "--no-lint", "--net=bogus"]);
    assert!(code == EXIT_USAGE && err.contains("--net must be"), "code {code} {err:?}");
}

/// `TestLintBeforeRun`.
#[test]
fn lint_before_run() {
    // ${{ unknown.thing }} is a type error that jactionlint reports and GitHub rejects
    let Some(r) = home_repo(
        "on: push\njobs:\n  j:\n    runs-on: self-hosted\n    steps:\n      - run: echo ${{ unknown.thing }}\n",
    ) else {
        return;
    };
    let (code, out, err) = r.run_in(&["w", "--sandbox=off"]);
    assert!(
        code == EXIT_ERROR
            && out.is_empty()
            && err.contains(r#"undefined variable "unknown""#)
            && err.contains("pass --no-lint"),
        "lint did not stop the run: code {code}\n{out}\n{err}"
    );
    let (code, out, _) = r.run_in(&["w", "--sandbox=off", "--no-lint"]);
    assert!(code == 0 && out.contains("[step 1]"), "--no-lint: code {code}\n{out}");
}

/// `TestFailClosedWhenSandboxUnavailable`.
#[test]
fn fail_closed_when_sandbox_unavailable() {
    if cannot_run_steps().is_none() {
        eprintln!("skipped: the sandbox is available here");
        return;
    }
    let Some(r) = home_repo("on: push\njobs:\n  j:\n    runs-on: self-hosted\n    steps:\n      - run: echo hi\n")
    else {
        return;
    };
    let (code, out, err) = r.run_in(&["w", "--no-lint"]);
    assert!(
        code == EXIT_ERROR && out.is_empty() && err.contains("nothing was run") && err.contains("--sandbox=off"),
        "code {code}\n{out}\n{err}"
    );
}

/// `TestRunsOnOfAnotherOSIsSkipped`.
#[test]
fn runs_on_of_another_os_is_skipped() {
    let other = if cfg!(target_os = "linux") { "macos-latest" } else { "ubuntu-latest" };
    let Some(r) = home_repo(&format!(
        "on: push\njobs:\n  j:\n    runs-on: {other}\n    steps:\n      - run: echo never\n  k:\n    runs-on: [self-hosted, my-label]\n    steps:\n      - run: echo neutral labels run here\n"
    )) else {
        return;
    };
    let (code, out, err) = r.run_in(&["w", "--no-lint", "--sandbox=off"]);
    assert!(
        code == 0
            && out.contains(&format!("[job] j: skipped (runs-on {other} needs "))
            && !out.contains("never")
            && out.contains("neutral labels run here"),
        "code {code}\n{out}\n{err}"
    );
}

/// A step cannot have the runner write the script of the next step through a link it left at that path in
/// RUNNER_TEMP, onto a file of this machine that the sandbox keeps from it.
#[test]
fn next_script_is_not_written_through_a_link() {
    let Some(r) = action_repo("", &[]) else { return };
    let victim = r.base.join("victim");
    std::fs::write(&victim, "keep\n").unwrap();
    r.set_workflow(&format!(
        "on: push\njobs:\n  j:\n    runs-on: self-hosted\n    steps:\n      - run: ln -s '{}' \"$RUNNER_TEMP/step-2.sh\"\n        shell: bash\n      - run: echo second-ran\n        shell: bash\n",
        victim.display()
    ));
    let out = r.must_run(0, &[]);
    assert!(out.contains("second-ran"), "{out}");
    assert_eq!(std::fs::read_to_string(&victim).unwrap(), "keep\n", "the script was written through the link\n{out}");
}

/// With `--in-place` a step can write the checkout, but not the scratch area of its job: it cannot put a link to a
/// directory of the user in the place of RUNNER_TEMP, through which the runner would write the script of the next step
/// and the sandbox would let that step write.
#[test]
fn in_place_step_cannot_replace_runner_temp() {
    let Some(r) = action_repo("", &[]) else { return };
    let outside = r.base.join("fake-home");
    std::fs::create_dir(&outside).unwrap();
    r.set_workflow(&format!(
        concat!(
            "on: push\njobs:\n  j:\n    runs-on: self-hosted\n    steps:\n",
            "      - run: mv \"$RUNNER_TEMP\" moved || rm -rf \"$RUNNER_TEMP\" || true; ln -s '{}' \"$RUNNER_TEMP\" || true\n        shell: bash\n",
            "      - run: echo pwned > \"$RUNNER_TEMP/x\" || true; echo second-ran\n        shell: bash\n",
        ),
        outside.display()
    ));
    let out = r.must_run(0, &["--in-place"]);
    assert!(out.contains("second-ran"), "{out}");
    let left: Vec<_> = std::fs::read_dir(&outside).unwrap().filter_map(|e| e.ok()).map(|e| e.file_name()).collect();
    assert!(left.is_empty(), "the runner or a step wrote through the link: {left:?}\n{out}");
}

/// `github.workspace` is the workspace of the job, as GITHUB_WORKSPACE is, so a later step sees through it the files
/// that an earlier one wrote to the copy of the checkout.
#[test]
fn github_workspace_is_the_copy() {
    if let Some(why) = cannot_run_steps() {
        eprintln!("skipped: {why}");
        return;
    }
    let Some(r) = home_repo(concat!(
        "on: push\njobs:\n  j:\n    runs-on: self-hosted\n    steps:\n",
        "      - run: echo generated > generated.txt\n",
        "      - run: test \"${{ github.workspace }}\" = \"$GITHUB_WORKSPACE\" && cat \"${{ github.workspace }}/generated.txt\"\n",
    )) else {
        return;
    };
    let (code, out, err) = r.run_in(&["w", "--no-lint"]);
    assert!(code == 0 && out.contains("generated"), "code {code}\n{out}\n{err}");
    assert!(!r.dir.join("generated.txt").exists(), "a file leaked into the checkout");
}
