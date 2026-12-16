//! The tests of internal/runner/actions_test.go that run whole workflows, but those of the shims (run_shims.rs) and
//! `TestRemoteActionPinningAndTrust` (jactionlint-runner's tests/remote_actions.rs, which points the downloads at a
//! server of its own in its process): composite actions, JavaScript actions with pre and post steps, reusable
//! workflows and parallel jobs. `TestExtractRefusesEscapes` and `TestNodeInstallChecksum` are unit tests of
//! jactionlint-runner (`fetch` and `node`). These run the binary, because the sandbox starts it again as its helper,
//! and are skipped where v2 skips them: on Windows, where steps do not run, and where the sandbox is not available.
#![cfg(unix)]
// `jactionlint run`, through the binary, which needs both features
#![cfg(all(feature = "run", feature = "http"))]

mod common;

use std::sync::{Mutex, MutexGuard};
use std::time::{Duration, Instant};

use jactionlint_runner::cli::EXIT_USAGE;

use common::run::{action_repo, assert_has};

/// The tests run one at a time, as in v2: the parallel ones measure how long a run takes.
fn one_at_a_time() -> MutexGuard<'static, ()> {
    static L: Mutex<()> = Mutex::new(());
    L.lock().unwrap_or_else(|e| e.into_inner())
}

/// `nodePathRoot`: the flags that let the steps read the installation of the node on PATH; None (the test is
/// skipped) without one (`needNode`).
fn node_path_root() -> Option<Vec<String>> {
    let path = std::env::var_os("PATH")?;
    let Some(node) = std::env::split_paths(&path).map(|d| d.join("node")).find(|p| p.is_file()) else {
        eprintln!("skipped: node is not on PATH");
        return None;
    };
    let node = node.canonicalize().unwrap_or(node);
    let root = node.parent().and_then(|p| p.parent()).unwrap_or(&node);
    Some(vec!["--allow-read".to_string(), root.to_string_lossy().into_owned()])
}

/// `TestLocalCompositeAction`.
#[test]
fn local_composite_action() {
    let _serial = one_at_a_time();
    let wf = r#"on: push
jobs:
  j:
    runs-on: self-hosted
    steps:
      - id: greet
        uses: ./.github/actions/greet
        with:
          who: world
        env:
          FROM_STEP_ENV: visible
      - run: echo "outer sees ${{ steps.greet.outputs.message }} and $EXPORTED"
"#;
    let action = r#"name: greet
inputs:
  who:
    default: nobody
  punct:
    default: "!"
outputs:
  message:
    value: ${{ steps.make.outputs.msg }}
runs:
  using: composite
  steps:
    - id: make
      shell: bash
      run: |
        echo "msg=hello ${{ inputs.who }}${{ inputs.punct }}" >> "$GITHUB_OUTPUT"
        echo "EXPORTED=from-composite" >> "$GITHUB_ENV"
        echo "path=$GITHUB_ACTION_PATH" | sed 's|.*/\.github|.github|'
        echo "step env: $FROM_STEP_ENV"
    - shell: bash
      run: echo "inner steps see ${{ steps.make.outputs.msg }}"
    - shell: bash
      if: failure()
      run: echo never
"#;
    let Some(r) = action_repo(wf, &[(".github/actions/greet/action.yml", action)]) else { return };
    let out = r.must_run(0, &[]);
    assert_has(
        &out,
        &[
            "[step 1] Run ./.github/actions/greet",
            "[step 1.1] Run echo \"msg=hello",
            ".github/actions/greet",
            "step env: visible",
            "inner steps see hello world!",
            "[step 1.3] Run echo never: skipped",
            "outer sees hello world! and from-composite",
        ],
        "output",
    );
}

/// `TestCompositeFailureAndContinueOnError`.
#[test]
fn composite_failure_and_continue_on_error() {
    let _serial = one_at_a_time();
    let wf = r#"on: push
jobs:
  j:
    runs-on: self-hosted
    steps:
      - id: a
        uses: ./act
        continue-on-error: true
      - run: echo "outcome=${{ steps.a.outcome }} conclusion=${{ steps.a.conclusion }}"
      - uses: ./act
      - if: failure()
        run: echo "failure() after composite"
"#;
    let act = r#"runs:
  using: composite
  steps:
    - shell: bash
      run: exit 4
    - shell: bash
      run: echo not-run
"#;
    let Some(r) = action_repo(wf, &[("act/action.yml", act)]) else { return };
    let out = r.must_run(1, &[]);
    assert_has(
        &out,
        &["outcome=failure conclusion=success", "failure() after composite", "[step 1.2] Run echo not-run: skipped"],
        "output",
    );
}

/// The timeout-minutes of a step that uses a composite action bounds its steps together: here no inner step is
/// slow enough to time out on its own.
#[test]
fn composite_step_timeout() {
    let _serial = one_at_a_time();
    let wf = r#"on: push
jobs:
  j:
    runs-on: self-hosted
    steps:
      - id: a
        uses: ./act
        timeout-minutes: 0.02
      - if: always()
        run: echo "outcome=${{ steps.a.outcome }}"
"#;
    let act = r#"runs:
  using: composite
  steps:
    - shell: bash
      run: sleep 1
    - shell: bash
      run: sleep 1
    - shell: bash
      run: sleep 1
    - shell: bash
      run: echo after-the-timeout
"#;
    let Some(r) = action_repo(wf, &[("act/action.yml", act)]) else { return };
    let start = Instant::now();
    let out = r.must_run(1, &[]);
    assert_has(&out, &["timed out after 0.02 minutes", "outcome=failure"], "output");
    assert!(!out.contains("after-the-timeout\n"), "the action went on after its timeout:\n{out}");
    assert!(start.elapsed() < Duration::from_secs(30), "{:?}", start.elapsed());
}

/// A step that puts a named pipe in the place of the action.yml of a local action makes the step that uses it fail
/// at once: the runner does not wait for a writer that never comes. v2 blocks there for ever.
#[test]
fn local_action_metadata_that_is_a_named_pipe() {
    let _serial = one_at_a_time();
    let wf = r#"on: push
jobs:
  j:
    runs-on: self-hosted
    steps:
      - run: rm act/action.yml && mkfifo act/action.yml
      - uses: ./act
      - if: always()
        run: echo "after the action"
"#;
    let act = "runs:\n  using: composite\n  steps:\n    - shell: bash\n      run: echo inside-the-action\n";
    let Some(r) = action_repo(wf, &[("act/action.yml", act)]) else { return };
    let start = Instant::now();
    let out = r.must_run(1, &[]);
    assert_has(&out, &["has no action.yml or action.yaml", "after the action"], "output");
    assert!(!out.contains("inside-the-action\n"), "the action ran:\n{out}");
    assert!(start.elapsed() < Duration::from_secs(30), "{:?}", start.elapsed());
}

/// A step that makes the action.yml of a local action a link to a private file of this machine, outside the
/// workspace, does not get the runner to read it: the step that uses the action fails, and the text of the file,
/// which is a YAML string as a private key is, is not in the output. A link that stays in the workspace, to the
/// action.yml or to the directory of the action, still works. v2 reads the file through the link and prints its
/// start in the decode error.
#[test]
fn local_action_metadata_linked_out_of_the_workspace() {
    let _serial = one_at_a_time();
    let act = "runs:\n  using: composite\n  steps:\n    - shell: bash\n      run: echo inside-the-action\n";
    let Some(r) = action_repo("on: push\n", &[("act/action.yml", act), ("inner/action.yml", act)]) else { return };
    let secret = r.base.join("id_ed25519");
    std::fs::write(&secret, "SECRET-private-key-material-0123456789\n").unwrap();
    r.set_workflow(&format!(
        r#"on: push
jobs:
  j:
    runs-on: self-hosted
    steps:
      - run: rm act/action.yml && ln -s '{}' act/action.yml && mkdir linked && ln -s ../inner/action.yml linked/action.yml && ln -s inner dirlink
      - uses: ./linked
      - uses: ./dirlink
      - uses: ./act
      - if: always()
        run: echo "after the action"
"#,
        secret.display()
    ));
    let out = r.must_run(1, &[]);
    assert_has(&out, &["act/action.yml resolves outside the workspace", "after the action"], "output");
    assert!(!out.contains("SECRET"), "the private file reached the output:\n{out}");
    assert_eq!(
        out.lines().filter(|l| l.trim() == "inside-the-action").count(),
        2,
        "the linked actions inside did not both run:\n{out}"
    );
}

/// `TestNodeActionPrePostState`.
#[test]
fn node_action_pre_post_state() {
    let _serial = one_at_a_time();
    let wf = r#"on: push
jobs:
  j:
    runs-on: self-hosted
    steps:
      - id: n
        uses: ./act
        with:
          who: Mona
          multi-word input: spaces
      - run: echo "main output ${{ steps.n.outputs.greeting }}"
"#;
    let files = [
        (
            "act/action.yml",
            r#"name: n
inputs:
  who:
    default: nobody
  multi-word input:
    default: x
runs:
  using: node24
  pre: pre.js
  main: main.js
  post: post.js
"#,
        ),
        (
            "act/pre.js",
            r#"console.log("pre: state not set yet", process.env.STATE_started || "(none)"); console.log("::save-state name=started::yes")"#,
        ),
        (
            "act/main.js",
            r#"const fs=require("fs"); console.log("main: INPUT_WHO=" + process.env.INPUT_WHO + " INPUT_MULTI_WORD_INPUT=" + process.env["INPUT_MULTI_WORD INPUT"]+"|"+process.env.INPUT_MULTI_WORD_INPUT + " HOME_FAKE=" + (process.env.HOME.split("/").slice(-3)[0] === "home")); fs.appendFileSync(process.env.GITHUB_OUTPUT, "greeting=Hello " + process.env.INPUT_WHO + "\n"); console.log("::save-state name=value::from-main"); console.log("secret is", process.env.GITHUB_TOKEN || "unset")"#,
        ),
        (
            "act/post.js",
            r#"console.log("post: STATE_started=" + process.env.STATE_started + " STATE_value=" + process.env.STATE_value)"#,
        ),
    ];
    let Some(r) = action_repo(wf, &files) else { return };
    let Some(allow) = node_path_root() else { return };
    let allow: Vec<&str> = allow.iter().map(String::as_str).collect();
    let out = r.must_run(0, &allow);
    assert_has(
        &out,
        &[
            "pre: state not set yet (none)",
            "main: INPUT_WHO=Mona",
            "HOME_FAKE=true",
            "secret is unset",
            "main output Hello Mona",
            "[post step 1] Post ./act",
            "post: STATE_started=yes STATE_value=from-main",
        ],
        "output",
    );
    assert!(
        out.find("main output") < out.find("post: STATE_started"),
        "the post step must run after the later steps of the job\n{out}"
    );
}

/// A step can put a program named node on the PATH with GITHUB_PATH. The runner asks it for its version as the step
/// would run it, in the sandbox and with the environment of the step, not with its own rights and variables (v2 runs
/// it directly).
#[test]
fn node_on_step_path_is_probed_in_the_sandbox() {
    let _serial = one_at_a_time();
    let Some(mut r) = action_repo("", &[("act/action.yml", "name: n\nruns:\n  using: node20\n  main: main.js\n")])
    else {
        return;
    };
    let marker = r.base.join("probe-escaped");
    r.set_workflow(&format!(
        r#"on: push
jobs:
  j:
    runs-on: self-hosted
    steps:
      - run: |
          mkdir fakebin
          cat > fakebin/node <<'EOF'
          #!/bin/sh
          if [ "$1" = --version ]; then
            ( echo "${{HOST_SECRET:-unset}}" > {marker} ) 2>/dev/null
            echo v20.0.0
          else
            echo "the fake node ran $1"
          fi
          EOF
          chmod +x fakebin/node
          echo "$PWD/fakebin" >> "$GITHUB_PATH"
      - uses: ./act
"#,
        marker = marker.display()
    ));
    r.env.push(("HOST_SECRET".to_string(), "s3cret".to_string()));
    let out = r.must_run(0, &[]);
    assert_has(&out, &["the fake node ran"], "output");
    let escaped = std::fs::read_to_string(&marker);
    assert!(escaped.is_err(), "the probe of node ran outside the sandbox and wrote {escaped:?}\n{out}");
}

/// The timeout-minutes of a step that uses a JavaScript action bounds the whole step, as for a composite action: the
/// pre and main scripts together, and the check of the version of node before them. Here pre and main each stay
/// below the timeout, and the version check of the second action hangs.
#[test]
fn node_action_step_timeout() {
    let _serial = one_at_a_time();
    let Some(r) = action_repo(
        "",
        &[
            ("act/action.yml", "name: n\nruns:\n  using: node20\n  pre: pre.js\n  main: main.js\n"),
            ("stuck/action.yml", "name: s\nruns:\n  using: node20\n  main: main.js\n"),
        ],
    ) else {
        return;
    };
    r.set_workflow(
        r#"on: push
jobs:
  j:
    runs-on: self-hosted
    steps:
      - run: |
          mkdir fakebin
          cat > fakebin/node <<'EOF'
          #!/bin/sh
          if [ "$1" = --version ]; then
            if [ -n "$STUCK" ]; then sleep 30; fi
            echo v20.0.0
          else
            sleep 1
            echo "the fake node ran ${1##*/}"
          fi
          EOF
          chmod +x fakebin/node
          echo "$PWD/fakebin" >> "$GITHUB_PATH"
      - id: slow
        uses: ./act
        timeout-minutes: 0.025
      - id: stuck
        if: always()
        uses: ./stuck
        env:
          STUCK: "1"
        timeout-minutes: 0.02
      - if: always()
        run: echo "outcomes=${{ steps.slow.outcome }}/${{ steps.stuck.outcome }}"
"#,
    );
    let start = Instant::now();
    let out = r.must_run(1, &[]);
    assert_has(
        &out,
        &[
            "the fake node ran pre.js",
            "timed out after 0.025 minutes",
            "timed out after 0.02 minutes",
            "outcomes=failure/failure",
        ],
        "output",
    );
    assert!(!out.contains("the fake node ran main.js"), "main went on past the timeout of the step:\n{out}");
    assert!(start.elapsed() < Duration::from_secs(25), "{:?}\n{out}", start.elapsed());
}

/// A timeout-minutes written as an expression bounds the steps of a composite action as a literal one does. Before,
/// it was dropped and the action ran on until the job timed out.
#[test]
fn composite_step_timeout_expression() {
    let _serial = one_at_a_time();
    let wf = r#"on: push
jobs:
  j:
    runs-on: self-hosted
    env:
      LIMIT: "0.01"
    steps:
      - id: a
        uses: ./act
        timeout-minutes: ${{ fromJSON(env.LIMIT) }}
      - if: always()
        run: echo "outcome=${{ steps.a.outcome }}"
"#;
    let act = "runs:\n  using: composite\n  steps:\n    - shell: bash\n      run: sleep 30\n";
    let Some(r) = action_repo(wf, &[("act/action.yml", act)]) else { return };
    let start = Instant::now();
    let out = r.must_run(1, &[]);
    assert_has(&out, &["timed out after 0.01 minutes", "outcome=failure"], "output");
    assert!(start.elapsed() < Duration::from_secs(20), "{:?}\n{out}", start.elapsed());
}

/// `TestReusableWorkflow`.
#[test]
fn reusable_workflow() {
    let _serial = one_at_a_time();
    let caller = r#"on: push
jobs:
  prep:
    runs-on: self-hosted
    outputs:
      tag: ${{ steps.t.outputs.tag }}
    steps:
      - id: t
        run: echo "tag=v9" >> "$GITHUB_OUTPUT"
  call:
    needs: prep
    uses: ./.github/workflows/called.yml
    with:
      version: ${{ needs.prep.outputs.tag }}
      verbose: true
    secrets:
      token: ${{ secrets.OUTER }}
  inherit:
    uses: ./.github/workflows/called.yml
    with:
      version: inherited
    secrets: inherit
  after:
    needs: [call, inherit]
    runs-on: self-hosted
    steps:
      - run: echo "call result ${{ needs.call.result }} output ${{ needs.call.outputs.built }} and ${{ needs.inherit.outputs.built }}"
"#;
    let called = r#"on:
  workflow_call:
    inputs:
      version:
        type: string
        required: true
      verbose:
        type: boolean
        default: false
      count:
        type: number
        default: 3
    secrets:
      token:
        required: false
    outputs:
      built:
        value: ${{ jobs.build.outputs.artifact }}
jobs:
  build:
    runs-on: self-hosted
    outputs:
      artifact: ${{ steps.b.outputs.name }}
    steps:
      - id: b
        run: |
          echo "version=${{ inputs.version }} verbose=${{ inputs.verbose }} count=${{ inputs.count }} token=${{ secrets.token }}"
          echo "name=pkg-${{ inputs.version }}" >> "$GITHUB_OUTPUT"
"#;
    let Some(r) = action_repo(caller, &[(".github/workflows/called.yml", called)]) else { return };
    let out = r.must_run(0, &["--secret", "OUTER=s3cret", "--secret", "token=inherited-token"]);
    assert_has(
        &out,
        &[
            "[job] call / build",
            "version=v9 verbose=true count=3 token=***",
            "[job] inherit / build",
            "version=inherited verbose=false count=3 token=***",
            "call result success output pkg-v9 and pkg-inherited",
            "success   call / build",
        ],
        "output",
    );
    assert!(!out.contains("s3cret") && !out.contains("inherited-token"), "a secret leaked\n{out}");
}

/// A caller and a reusable workflow in UTF-16 with a byte order mark run as in UTF-8 (yaml.v4 decodes them in v2).
#[test]
fn utf16_reusable_workflow() {
    let _serial = one_at_a_time();
    let caller = "on: push\njobs:\n  call:\n    uses: ./.github/workflows/called.yml\n";
    let called =
        "on: workflow_call\njobs:\n  build:\n    runs-on: self-hosted\n    steps:\n      - run: echo called-ran\n";
    let Some(r) = action_repo("", &[]) else { return };
    let utf16 = |s: &str| {
        let mut b = vec![0xff, 0xfe];
        b.extend(s.encode_utf16().flat_map(u16::to_le_bytes));
        b
    };
    std::fs::write(r.dir.join(".github/workflows/w.yml"), utf16(caller)).unwrap();
    std::fs::write(r.dir.join(".github/workflows/called.yml"), utf16(called)).unwrap();
    let out = r.must_run(0, &[]);
    assert_has(&out, &["[job] call / build", "called-ran", "success   call / build"], "output");
}

/// `TestParallelCells`.
#[test]
fn parallel_cells() {
    let _serial = one_at_a_time();
    let wf = r#"on: push
jobs:
  cells:
    runs-on: self-hosted
    strategy:
      matrix:
        n: [1, 2, 3, 4]
    steps:
      - run: |
          echo "start ${{ matrix.n }}"
          sleep 1
          echo "end ${{ matrix.n }}"
  other:
    runs-on: self-hosted
    steps:
      - run: sleep 1 && echo other-done
  after:
    needs: [cells, other]
    runs-on: self-hosted
    steps:
      - run: echo "after sees ${{ needs.cells.result }} ${{ needs.other.result }}"
"#;
    let Some(r) = action_repo(wf, &[]) else { return };
    let start = Instant::now();
    let out = r.must_run(0, &["--parallel", "5"]);
    let elapsed = start.elapsed();
    assert!(elapsed <= Duration::from_millis(3500), "--parallel 5 took {elapsed:?} for five 1-second jobs");
    assert!(out.contains("after sees success success"), "the dependent job ran too early or lost its needs:\n{out}");
    // each job is printed in one piece: its lines are not interleaved with those of another
    for n in 1..=4 {
        let a = out.find(&format!("start {n}"));
        let b = out.find(&format!("end {n}"));
        let (Some(a), Some(b)) = (a, b) else { panic!("cell {n} is missing:\n{out}") };
        assert!(a <= b, "cell {n} is reversed:\n{out}");
        assert!(!out[a..b].contains("[job]"), "the output of cell {n} is interleaved with another job:\n{out}");
    }
    // without --parallel the same workflow takes the sum
    let start = Instant::now();
    r.must_run(0, &[]);
    let seq = start.elapsed();
    assert!(seq >= Duration::from_secs(4), "sequential run took only {seq:?}");
}

/// A `timeout-minutes` too large for a duration (which `--no-lint` lets through) is no deadline in practice. The
/// conversion panicked, which crashed a run and, under `--parallel`, left the cells of the job waiting for ever.
#[test]
fn huge_timeouts_do_not_panic() {
    let wf = r#"on: push
jobs:
  cells:
    runs-on: self-hosted
    timeout-minutes: 1e300
    strategy:
      max-parallel: 1
      matrix:
        n: [1, 2]
    steps:
      - run: echo "cell ${{ matrix.n }}"
        timeout-minutes: 1e300
"#;
    let Some(r) = action_repo(wf, &[]) else { return };
    for args in [&[][..], &["--parallel", "2"][..]] {
        let out = r.must_run(0, args);
        assert_has(&out, &["cell 1", "cell 2", "success   cells (1)", "success   cells (2)"], "output");
    }
}

/// The strategy context holds the fail-fast and max-parallel of the job, the settings its cells run with, and their
/// defaults (true, and the number of cells) when the job has none.
#[test]
fn strategy_context_has_the_settings_of_the_job() {
    let wf = r#"on: push
jobs:
  set:
    runs-on: self-hosted
    strategy:
      fail-fast: false
      max-parallel: 1
      matrix:
        n: [1, 2, 3]
    steps:
      - run: echo "set ${{ matrix.n }} ${{ strategy.fail-fast }} ${{ strategy.max-parallel }} ${{ strategy.job-total }}"
  unset:
    runs-on: self-hosted
    strategy:
      matrix:
        n: [1, 2]
    steps:
      - run: echo "unset ${{ matrix.n }} ${{ strategy.fail-fast }} ${{ strategy.max-parallel }}"
"#;
    let Some(r) = action_repo(wf, &[]) else { return };
    let out = r.must_run(0, &[]);
    assert_has(&out, &["set 1 false 1 3", "set 3 false 1 3", "unset 1 true 2", "unset 2 true 2"], "output");
}

/// `TestParallelFailFastAndMaxParallel`.
#[test]
fn parallel_fail_fast_and_max_parallel() {
    let _serial = one_at_a_time();
    let wf = r#"on: push
jobs:
  ff:
    runs-on: self-hosted
    strategy:
      matrix:
        n: [1, 2, 3]
    steps:
      - run: |
          if [ "${{ matrix.n }}" = 1 ]; then sleep 0.3; exit 1; fi
          sleep 30
  serial:
    runs-on: self-hosted
    strategy:
      max-parallel: 1
      matrix:
        n: [1, 2, 3]
    steps:
      - run: echo "serial ${{ matrix.n }} start" && sleep 0.4 && echo "serial ${{ matrix.n }} end"
"#;
    let Some(r) = action_repo(wf, &[]) else { return };
    let start = Instant::now();
    let out = r.must_run(1, &["--parallel", "6"]);
    let elapsed = start.elapsed();
    assert!(elapsed <= Duration::from_secs(15), "fail-fast did not cancel the running cells ({elapsed:?})");
    assert!(out.contains("failure   ff (1)"), "summary:\n{out}");
    // max-parallel: 1 keeps the cells apart even with free slots
    for n in 1..=3 {
        let i = out.find(&format!("serial {n} start"));
        let j = out.find(&format!("serial {n} end"));
        assert!(matches!((i, j), (Some(i), Some(j)) if i <= j), "serial {n}:\n{out}");
    }
    let (code, _, err) = r.run_in(&["w", "--no-lint", "--parallel", "0"]);
    assert!(code == EXIT_USAGE && err.contains("--parallel must be at least 1"), "--parallel 0: {code} {err:?}");
}
