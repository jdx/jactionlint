//! The tests of containers_test.go, in its order.

use std::path::Path;
use std::process::Command;
use std::time::{Duration, Instant};

use jactionlint_runner::cli::EXIT_USAGE;
use jactionlint_runner::platform::host_platform;
use jactionlint_runner::sandbox;

use super::{T, action_repo, fake_engine, must_run, read_log, repo_with, run_in, serve_node_builds};

pub(super) const TESTS: &[super::Test] = &[
    ("container_job", container_job),
    ("refused_option_stops_the_job", refused_option_stops_the_job),
    ("image_trust", image_trust),
    ("services", services),
    ("container_mode_linux_cells", container_mode_linux_cells),
    ("container_flags_conflict", container_flags_conflict),
    ("no_engine_skips_only_container_jobs", no_engine_skips_only_container_jobs),
    ("container_needs_to_see_the_run_directory", container_needs_to_see_the_run_directory),
    ("docker_actions", docker_actions),
    ("container_jobs_use_the_containers_platform", container_jobs_use_the_containers_platform),
    ("container_options_platform_wins", container_options_platform_wins),
    ("runner_context_of_a_host_job", runner_context_of_a_host_job),
    ("unhealthy_service_is_removed", unhealthy_service_is_removed),
    ("failed_setup_stops_the_services", failed_setup_stops_the_services),
    ("step_files_behind_links_are_not_used", step_files_behind_links_are_not_used),
    ("multiline_loader_variables_stay_off_the_client", multiline_loader_variables_stay_off_the_client),
    ("net_restricts_containers", net_restricts_containers),
    ("timed_out_docker_action_is_removed", timed_out_docker_action_is_removed),
    ("timed_out_docker_action_stops_in_docker", timed_out_docker_action_stops_in_docker),
    (
        "docker_action_timed_out_while_it_starts_is_removed_in_docker",
        docker_action_timed_out_while_it_starts_is_removed_in_docker,
    ),
    ("docker_action_output_and_status_in_docker", docker_action_output_and_status_in_docker),
    ("docker_action_chown_is_restricted", docker_action_chown_is_restricted),
    ("docker_action_chown_is_restricted_in_docker", docker_action_chown_is_restricted_in_docker),
    ("hung_kill_after_a_timed_out_step_still_removes", hung_kill_after_a_timed_out_step_still_removes),
];

const DIGEST_IMAGE: &str = "ubuntu:24.04@sha256:fe81560990fae86dc4743202b2cb4d3df98d0bcf949173cecef15ce1127ef852";

fn has_all(what: &str, s: &str, wants: &[&str]) {
    for want in wants {
        assert!(s.contains(want), "{what} lacks {want:?}\n{s}");
    }
}

/// `TestContainerJob`.
fn container_job() {
    let mut t = T::default();
    let (bin, log) = fake_engine(&mut t);
    let wf = format!(
        r#"on: push
jobs:
  j:
    runs-on: self-hosted
    container:
      image: {DIGEST_IMAGE}
      env:
        FROM_CONTAINER: from-the-container
      options: --memory 512m --cpus 1
    steps:
      - run: |
          echo "env=$FROM_CONTAINER path=$PATH"
          echo "out" > made.txt
      - run: echo "job context ${{{{ job.container.network }}}}" | sed -E 's/[0-9]+-[0-9]+/N-N/g'
"#
    );
    let dir = action_repo(&mut t, &wf, &[]);
    let out = must_run(&dir, 0, &["--container-engine", &bin]);
    has_all(
        "the output",
        &out,
        &[
            "env=from-the-container path=/usr/local/bin:/usr/bin:/bin",
            "job context jactionlint-N-N-net",
            "[job] j: success",
        ],
    );
    let l = read_log(&log);
    let tail = format!("--entrypoint tail {DIGEST_IMAGE} -f /dev/null");
    has_all(
        "the engine log",
        &l,
        &[
            "run -d --init --name jactionlint-",
            "--cap-drop=ALL --security-opt no-new-privileges --cap-add CHOWN",
            &tail,
            "--memory 512m --cpus 1",
            "--label jactionlint=1",
            "exec -i -w ",
            "rm -f -v jactionlint-",
            "network rm jactionlint-",
        ],
    );
    for bad in ["--privileged", "docker.sock", " -v /:/", "--network host", "--pid"] {
        assert!(!l.contains(bad), "the container command line has {bad:?}\n{l}");
    }
    assert!(!l.contains("tracked.txt"), "nothing but the run directories is mounted");
}

/// `TestRefusedOptionStopsTheJob`.
fn refused_option_stops_the_job() {
    let mut t = T::default();
    let (bin, log) = fake_engine(&mut t);
    let wf = format!(
        "on: push\njobs:\n  j:\n    runs-on: self-hosted\n    container:\n      image: {DIGEST_IMAGE}\n      options: --privileged\n    steps:\n      - run: echo never\n"
    );
    let dir = action_repo(&mut t, &wf, &[]);
    let out = must_run(&dir, 1, &["--container-engine", &bin]);
    assert!(
        out.contains("--privileged is refused") && out.contains("--unsafe-container-options") && !out.contains("never"),
        "output:\n{out}"
    );
    assert!(!read_log(&log).contains("--privileged"), "the option reached the engine");
    // with --unsafe-container-options it is passed through
    must_run(&dir, 0, &["--container-engine", &bin, "--unsafe-container-options"]);
    assert!(read_log(&log).contains("--privileged"), "--unsafe-container-options did not pass the option");
}

/// `TestImageTrust`.
fn image_trust() {
    let mut t = T::default();
    let (bin, log) = fake_engine(&mut t);
    let wf = "on: push\njobs:\n  j:\n    runs-on: self-hosted\n    container: ubuntu:24.04\n    steps:\n      - run: echo ran\n";
    let dir = action_repo(&mut t, wf, &[]);
    let out = must_run(&dir, 1, &["--container-engine", &bin]);
    assert!(
        out.contains("is not pinned by digest") && out.contains("--trust-images"),
        "an unpinned image was not refused:\n{out}"
    );
    assert!(!read_log(&log).contains("pull"), "an unpinned image was pulled");
    let out = must_run(&dir, 0, &["--container-engine", &bin, "--trust-images"]);
    assert!(out.contains("pulling ubuntu:24.04") && out.contains("ran"), "--trust-images:\n{out}");
}

/// `TestServices`.
fn services() {
    let mut t = T::default();
    let (bin, log) = fake_engine(&mut t);
    let wf = r#"on: push
jobs:
  j:
    runs-on: self-hosted
    services:
      pg:
        image: postgres:16@sha256:aaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaa
        env:
          POSTGRES_PASSWORD: secret
        ports:
          - 5432
        options: --health-cmd pg_isready --health-interval 5s
      cache:
        image: redis@sha256:bbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbb
        ports:
          - 6000:6379
    steps:
      - run: |
          echo "postgres on localhost:${{ job.services.pg.ports['5432'] }}"
          echo "redis on localhost:${{ job.services.cache.ports['6379'] }}"
"#;
    let dir = action_repo(&mut t, wf, &[]);
    let out = must_run(&dir, 0, &["--container-engine", &bin]);
    has_all(
        "the output",
        &out,
        &["postgres on localhost:49153", "redis on localhost:49154", "starting the services of the job"],
    );
    let l = read_log(&log);
    has_all(
        "the engine log",
        &l,
        &[
            "--network-alias pg",
            "--network-alias cache",
            "-p 127.0.0.1::5432",
            "-p 127.0.0.1:6000:6379",
            "--health-cmd pg_isready --health-interval 5s",
            "--cap-drop=ALL",
            "rm -f -v jactionlint-",
            "network rm",
        ],
    );
    assert!(!l.contains("-p 5432") && !l.contains("-p 0.0.0.0"), "a port was published on every interface\n{l}");
    // the steps ran on this machine: no job container
    assert!(!l.contains("--entrypoint tail"), "a job container was started for a job that only has services\n{l}");
}

/// `TestContainerModeLinuxCells`.
fn container_mode_linux_cells() {
    let mut t = T::default();
    let (bin, log) = fake_engine(&mut t);
    let wf = r#"on: push
jobs:
  j:
    runs-on: ${{ matrix.os }}
    strategy:
      matrix:
        os: [ubuntu-latest, ubuntu-22.04, macos-latest, windows-latest]
    steps:
      - run: echo "cell ${{ matrix.os }} sudo=$(sudo -n echo works)"
"#;
    let dir = action_repo(&mut t, wf, &[]);
    let out = must_run(&dir, 0, &["--container-engine", &bin, "--container", "--trust-images"]);
    for want in [
        "cell ubuntu-latest sudo=works",
        "cell ubuntu-22.04 sudo=works",
        "j (macos-latest): skipped (runs-on macos-latest needs macOS",
        "j (windows-latest): skipped (runs-on windows-latest needs Windows",
    ] {
        if want.contains("macos-latest") && cfg!(target_os = "macos") {
            continue; // on a Mac that cell runs on the host
        }
        assert!(out.contains(want), "output lacks {want:?}\n{out}");
    }
    has_all(
        "the engine log",
        &read_log(&log),
        &["ubuntu:24.04@sha256:fe81560990fae86d", "ubuntu:22.04@sha256:076e7bf8", "/usr/local/bin/sudo:ro"],
    );
    // one image for everything, and an image per label
    let one = format!("--container={DIGEST_IMAGE}");
    must_run(&dir, 0, &["--container-engine", &bin, &one]);
    must_run(
        &dir,
        0,
        &[
            "--container-engine",
            &bin,
            "--container",
            "--image",
            "ubuntu-22.04=alpine@sha256:cccccccccccccccccccccccccccccccccccccccccccccccccccccccccccccccc",
        ],
    );
    assert!(read_log(&log).contains("alpine@sha256:cccc"), "--image LABEL=IMAGE was not used");
    // a label without a default image
    let wf2 = wf.replace("[ubuntu-latest, ubuntu-22.04, macos-latest, windows-latest]", "[ubuntu-18.04]");
    std::fs::write(dir.join(".github/workflows/w.yml"), wf2).unwrap();
    let out = must_run(&dir, 0, &["--container-engine", &bin, "--container"]);
    assert!(
        out.contains("no default image for runs-on ubuntu-18.04") && out.contains("--image"),
        "missing default image:\n{out}"
    );
}

/// `TestContainerFlagsConflict`.
fn container_flags_conflict() {
    let mut t = T::default();
    let dir = repo_with(&mut t, &[("w.yml", "on: push\njobs:\n  j:\n    runs-on: x\n    steps: [{run: e}]\n")]);
    let (code, _, err) = run_in(&dir, &["w", "--no-lint", "--container", "--no-containers"]);
    assert!(code == EXIT_USAGE && err.contains("contradict"), "code {code} {err:?}");
}

/// `TestNoEngineSkipsOnlyContainerJobs`.
fn no_engine_skips_only_container_jobs() {
    let mut t = T::default();
    let wf = format!(
        r#"on: push
jobs:
  plain:
    runs-on: self-hosted
    steps:
      - run: echo plain job ran
  boxed:
    runs-on: self-hosted
    container: {DIGEST_IMAGE}
    steps:
      - run: echo never
  after:
    needs: [plain]
    runs-on: self-hosted
    steps:
      - run: echo after ran
"#
    );
    let dir = action_repo(&mut t, &wf, &[]);
    let out = must_run(&dir, 0, &["--container-engine", "no-such-engine-installed"]);
    has_all(
        "the output",
        &out,
        &[
            "plain job ran",
            "after ran",
            r#"[job] boxed: skipped (the container engine "no-such-engine-installed" is not installed"#,
        ],
    );
    let out = must_run(&dir, 0, &["--no-containers"]);
    assert!(out.contains("boxed: skipped (it needs a container and --no-containers is set"), "--no-containers:\n{out}");
}

/// `TestContainerNeedsToSeeTheRunDirectory`.
fn container_needs_to_see_the_run_directory() {
    let mut t = T::default();
    let (bin, _) = fake_engine(&mut t);
    t.setenv("FAKE_DOCKER_NO_MOUNTS", "1");
    let wf = format!(
        "on: push\njobs:\n  j:\n    runs-on: self-hosted\n    container: {DIGEST_IMAGE}\n    steps:\n      - run: echo never\n"
    );
    let dir = action_repo(&mut t, &wf, &[]);
    let out = must_run(&dir, 1, &["--container-engine", &bin]);
    assert!(out.contains("cannot see the directories of this run") && !out.contains("never"), "output:\n{out}");
}

/// `TestDockerActions`.
fn docker_actions() {
    let mut t = T::default();
    let (bin, log) = fake_engine(&mut t);
    let wf = r#"on: push
jobs:
  j:
    runs-on: self-hosted
    steps:
      - uses: ./act
        with:
          who: Mona
      - uses: docker://alpine@sha256:dddddddddddddddddddddddddddddddddddddddddddddddddddddddddddddddd
        with:
          args: ignored
      - uses: docker://alpine:3.20
"#;
    let action = r#"name: d
inputs:
  who:
    default: nobody
runs:
  using: docker
  image: Dockerfile
  entrypoint: /entry.sh
  args:
    - hello
    - ${{ inputs.who }}
  env:
    FROM_ACTION: yes
"#;
    let dir = action_repo(&mut t, wf, &[("act/action.yml", action), ("act/Dockerfile", "FROM scratch\n")]);
    let out = must_run(&dir, 1, &["--container-engine", &bin]);
    let l = read_log(&log);
    has_all(
        "the engine log",
        &l,
        &[
            "build -q -t jactionlint-action:",
            "-f ",
            "create --rm --init --label jactionlint=1 --workdir /github/workspace",
            "start -a jactionlint-",
            "--cap-drop=ALL",
            ":/github/workspace",
            ":/github/home",
            ":/github/file_commands",
            ":/github/workflow/event.json:ro",
            ":/opt/hostedtoolcache",
            "--entrypoint /entry.sh jactionlint-action:",
            " hello Mona",
            "ENVFILE:",
            "INPUT_WHO=Mona",
            "FROM_ACTION=yes",
            "GITHUB_WORKSPACE=/github/workspace",
            "HOME=/github/home",
            "GITHUB_OUTPUT=/github/file_commands/output",
            "GITHUB_EVENT_PATH=/github/workflow/event.json",
            "RUNNER_TEMP=/github/runner_temp",
            "alpine@sha256:dddd",
        ],
    );
    assert!(
        !l.contains("PATH=/home") && !l.contains("\nPATH="),
        "the PATH of this machine reached a Docker action\n{l}"
    );
    assert!(out.contains("docker-action-output"), "output of the action is missing\n{out}");
    // the unpinned docker:// image is refused
    assert!(out.contains("alpine:3.20 is not pinned by digest"), "an unpinned docker:// image was not refused\n{out}");
}

/// `TestContainerJobsUseTheContainersPlatform`: a container job runs on the platform of its container, whatever
/// this machine is: its JavaScript actions get the Node.js build of that platform from the tool cache of that
/// platform, and runner.os/runner.arch are the container's.
fn container_jobs_use_the_containers_platform() {
    let mut t = T::default();
    let (bin, log) = fake_engine(&mut t);
    let ver = "24.99.0";
    let _dist = serve_node_builds(ver, &["linux-x64", "linux-arm64", "darwin-arm64", "darwin-x64"]);
    let wf = r#"on: push
jobs:
  j:
    runs-on: ubuntu-24.04
    steps:
      - uses: ./act
      - if: runner.os == 'Linux'
        run: echo "runner=${{ runner.os }}/${{ runner.arch }} env=$RUNNER_OS/$RUNNER_ARCH cache=$RUNNER_TOOL_CACHE ctx=${{ runner.tool_cache }} temp=$([ -n "$RUNNER_TEMP" ] && [ "${{ runner.temp }}" = "$RUNNER_TEMP" ] && echo true)"
"#;
    let dir = action_repo(
        &mut t,
        wf,
        &[
            ("act/action.yml", "name: n\nruns:\n  using: node24\n  main: main.js\n"),
            ("act/main.js", "console.log('main')\n"),
        ],
    );
    let cache = std::env::var("JACTIONLINT_CACHE_DIR").expect("homeRepo sets JACTIONLINT_CACHE_DIR");
    struct Case {
        name: &'static str,
        args: &'static [&'static str],
        default_plat: &'static str,
        image: &'static str,
        build: &'static str,
        runner: &'static str,
        tools: &'static str,
    }
    for c in [
        Case {
            name: "--platform linux/amd64",
            args: &["--platform", "linux/amd64"],
            default_plat: "linux/arm64",
            image: "linux/arm64",
            build: "linux-x64",
            runner: "Linux/X64",
            tools: "container-linux-amd64",
        },
        Case {
            name: "--platform linux/arm64",
            args: &["--platform", "linux/arm64/v8"],
            default_plat: "",
            image: "linux/amd64",
            build: "linux-arm64",
            runner: "Linux/ARM64",
            tools: "container-linux-arm64",
        },
        Case {
            name: "--platform linux/x86_64",
            args: &["--platform", "linux/x86_64"],
            default_plat: "",
            image: "linux/arm64",
            build: "linux-x64",
            runner: "Linux/X64",
            tools: "container-linux-amd64",
        },
        Case {
            name: "DOCKER_DEFAULT_PLATFORM",
            args: &[],
            default_plat: "linux/aarch64",
            image: "linux/amd64",
            build: "linux-arm64",
            runner: "Linux/ARM64",
            tools: "container-linux-arm64",
        },
        Case {
            name: "an arm64 image",
            args: &[],
            default_plat: "",
            image: "linux/arm64",
            build: "linux-arm64",
            runner: "Linux/ARM64",
            tools: "container-linux-arm64",
        },
        Case {
            name: "an amd64 image",
            args: &[],
            default_plat: "",
            image: "linux/amd64",
            build: "linux-x64",
            runner: "Linux/X64",
            tools: "container-linux-amd64",
        },
    ] {
        t.setenv("FAKE_IMAGE_PLATFORM", c.image);
        t.setenv("DOCKER_DEFAULT_PLATFORM", c.default_plat);
        let _ = std::fs::remove_file(&log);
        let mut args = vec!["--container-engine", bin.as_str(), "--container"];
        args.extend(c.args);
        let out = must_run(&dir, 0, &args);
        let tools = Path::new(&cache).join("toolcache").join(c.tools).to_string_lossy().into_owned();
        let build = format!("node build {}", c.build);
        let runner = format!("runner={} env={} cache={tools} ctx={tools} temp=true", c.runner, c.runner);
        has_all(c.name, &out, &[&build, &runner]);
        let l = read_log(&log);
        assert!(
            l.contains(&format!("-v {tools}:{tools}")),
            "{}: the tool cache of {} is not mounted\n{l}",
            c.name,
            c.tools
        );
    }
    // each platform has its own tool cache, and its build is in it
    for (tools, arch) in [("container-linux-amd64", "x64"), ("container-linux-arm64", "arm64")] {
        let p = Path::new(&cache).join("toolcache").join(tools).join("node").join(ver).join(arch).join("bin/node");
        assert!(p.exists(), "no Node.js in the tool cache {tools}");
    }
    for other in [
        format!("container-linux-amd64/node/{ver}/arm64"),
        format!("container-linux-arm64/node/{ver}/x64"),
        format!("{}/node", host_platform()),
    ] {
        assert!(
            !Path::new(&cache).join("toolcache").join(&other).exists(),
            "{other} exists: a container's Node.js went to the tool cache of another platform or of this machine"
        );
    }
}

/// `TestContainerOptionsPlatformWins`: with --unsafe-container-options, a --platform in container.options comes
/// last on the docker run line and so wins; the Node.js build, the pull and runner.arch follow it.
fn container_options_platform_wins() {
    let mut t = T::default();
    let (bin, log) = fake_engine(&mut t);
    let _dist = serve_node_builds("24.99.0", &["linux-x64", "linux-arm64"]);
    let wf = format!(
        r#"on: push
jobs:
  j:
    runs-on: ubuntu-24.04
    container:
      image: {DIGEST_IMAGE}
      options: --platform=linux/arm64 -e CACHE=${{{{ runner.tool_cache }}}}
    steps:
      - uses: ./act
      - run: echo "runner=${{{{ runner.arch }}}}"
"#
    );
    let dir = action_repo(
        &mut t,
        &wf,
        &[
            ("act/action.yml", "name: n\nruns:\n  using: node24\n  main: main.js\n"),
            ("act/main.js", "console.log('main')\n"),
        ],
    );
    t.setenv("FAKE_IMAGE_PLATFORM", "linux/amd64");
    let out =
        must_run(&dir, 0, &["--container-engine", &bin, "--unsafe-container-options", "--platform", "linux/amd64"]);
    assert!(
        out.contains("node build linux-arm64") && out.contains("runner=ARM64"),
        "the job did not follow the --platform of its options\n{out}"
    );
    let l = read_log(&log);
    assert!(
        !l.contains("pull") || l.contains("--platform linux/arm64"),
        "the image was not pulled for linux/arm64\n{l}"
    );
    // the options see the container's tool cache, and the platform chosen is the last on the docker run line
    let cache = std::env::var("JACTIONLINT_CACHE_DIR").unwrap();
    let want = format!("-e CACHE={}", Path::new(&cache).join("toolcache/container-linux-arm64").to_string_lossy());
    assert!(l.contains(&want), "the options were not read with the container's runner context: no {want:?}\n{l}");
    assert!(
        l.contains("--platform linux/arm64 -w "),
        "docker run does not end its options with the chosen platform\n{l}"
    );
}

/// `TestRunnerContextOfAHostJob`: a job on this machine reports this machine's runner, with the directories of the
/// job.
fn runner_context_of_a_host_job() {
    let mut t = T::default();
    let wf = r#"on: push
jobs:
  j:
    runs-on: self-hosted
    steps:
      - run: echo "runner=${{ runner.os }}/${{ runner.arch }} env=$RUNNER_OS/$RUNNER_ARCH temp=$([ -n "$RUNNER_TEMP" ] && [ "${{ runner.temp }}" = "$RUNNER_TEMP" ] && echo same) tools=$([ -n "$RUNNER_TOOL_CACHE" ] && [ "${{ runner.tool_cache }}" = "$RUNNER_TOOL_CACHE" ] && echo same)"
"#;
    let dir = action_repo(&mut t, wf, &[]);
    let out = must_run(&dir, 0, &[]);
    let host = host_platform();
    let r = format!("{}/{}", host.runner_os(), host.runner_arch());
    let want = format!("runner={r} env={r} temp=same tools=same");
    assert!(out.contains(&want), "output lacks {want:?}\n{out}");
}

/// A service that starts but does not become healthy is removed with the network.
fn unhealthy_service_is_removed() {
    let mut t = T::default();
    let (bin, log) = fake_engine(&mut t);
    t.setenv("FAKE_HEALTH", "unhealthy");
    let wf = r#"on: push
jobs:
  j:
    runs-on: self-hosted
    services:
      pg:
        image: postgres:16@sha256:aaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaa
        options: --health-cmd pg_isready
    steps:
      - run: echo never
"#;
    let dir = action_repo(&mut t, wf, &[]);
    let out = must_run(&dir, 1, &["--container-engine", &bin]);
    assert!(out.contains("service pg: the container became unhealthy") && !out.contains("never"), "output:\n{out}");
    let l = read_log(&log);
    let rm = l.lines().find(|l| l.starts_with("rm -f -v ") && l.ends_with("-svc-pg"));
    assert!(rm.is_some(), "the unhealthy service was not removed\n{l}");
    assert!(l.lines().any(|l| l.starts_with("network rm ")), "the network was not removed\n{l}");
}

/// An error in the setup of the job container after the services started (an env value with a line break) stops
/// the services and removes the network.
fn failed_setup_stops_the_services() {
    let mut t = T::default();
    let (bin, log) = fake_engine(&mut t);
    let wf = format!(
        r#"on: push
jobs:
  j:
    runs-on: self-hosted
    container:
      image: {DIGEST_IMAGE}
      env:
        TWO: "a\nb"
    services:
      cache:
        image: redis@sha256:bbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbb
    steps:
      - run: echo never
"#
    );
    let dir = action_repo(&mut t, &wf, &[]);
    let out = must_run(&dir, 1, &["--container-engine", &bin]);
    assert!(
        out.contains("container env values with line breaks are not supported") && !out.contains("never"),
        "output:\n{out}"
    );
    let l = read_log(&log);
    assert!(!l.contains("--entrypoint tail"), "the job container was started\n{l}");
    let rm = l.lines().find(|l| l.starts_with("rm -f -v ") && l.ends_with("-svc-cache"));
    assert!(rm.is_some(), "the service was not removed\n{l}");
    assert!(l.lines().any(|l| l.starts_with("network rm ")), "the network was not removed\n{l}");
}

/// A step in a job container can write to the directory of the step files. A link it leaves at the directory of a
/// later step must not make the runner create that step's files in a directory of this machine, and a link it puts in
/// the place of its own directory must not make the runner read files of this machine as its GITHUB_ENV.
fn step_files_behind_links_are_not_used() {
    let mut t = T::default();
    let (bin, _) = fake_engine(&mut t);
    let host = t.temp_dir();
    let (planted, swapped) = (host.join("planted"), host.join("swapped"));
    for d in [&planted, &swapped] {
        std::fs::create_dir(d).unwrap();
        std::fs::write(d.join("env"), "LEAK=host-secret\n").unwrap();
    }
    let wf = format!(
        r#"on: push
jobs:
  j:
    runs-on: self-hosted
    container:
      image: {DIGEST_IMAGE}
    steps:
      - run: ln -s '{}' "$(dirname "$GITHUB_ENV")/../step-2"
      - run: |
          d=$(dirname "$GITHUB_ENV")
          mv "$d" "$d.old"
          ln -s '{}' "$d"
      - run: echo "leak=[$LEAK]"
"#,
        planted.display(),
        swapped.display()
    );
    let dir = action_repo(&mut t, &wf, &[]);
    let out = must_run(&dir, 0, &["--container-engine", &bin]);
    has_all("the output", &out, &["leak=[]", "a step replaced it?"]);
    assert!(!out.contains("host-secret"), "a file of this machine was read as GITHUB_ENV\n{out}");
    assert_eq!(
        std::fs::read_to_string(planted.join("env")).unwrap(),
        "LEAK=host-secret\n",
        "the files of a step were made in a directory of this machine\n{out}"
    );
}

/// A value with a line break reaches a container through the environment of the engine's client, which runs on this
/// machine. `LD_PRELOAD` with a line break, on a step of a container job or on a Docker action, would make the
/// client load a library that the workflow wrote, outside the container: the step fails and the client never gets
/// the variable. A multiline value under another name still reaches the container.
fn multiline_loader_variables_stay_off_the_client() {
    let mut t = T::default();
    let (bin, log) = fake_engine(&mut t);
    let wf = format!(
        r#"on: push
jobs:
  ctr:
    runs-on: self-hosted
    container:
      image: {DIGEST_IMAGE}
    steps:
      - run: echo "cert=[$CERT]" | tr '\n' ' '; echo
        env:
          CERT: "line one\nline two"
      - run: echo "ran $((40 + 2))"
        env:
          LD_PRELOAD: "/nonexistent-jactionlint/payload.so:\n"
  act:
    runs-on: self-hosted
    steps:
      - uses: docker://alpine@sha256:dddddddddddddddddddddddddddddddddddddddddddddddddddddddddddddddd
        env:
          LD_PRELOAD: "/nonexistent-jactionlint/payload.so:\n"
"#
    );
    let dir = action_repo(&mut t, &wf, &[]);
    let out = must_run(&dir, 1, &["--container-engine", &bin]);
    let l = read_log(&log);
    assert!(!l.contains("nonexistent-jactionlint"), "LD_PRELOAD of a step reached the engine's client\n{l}\n{out}");
    assert!(!out.contains("ran 42"), "the step ran with LD_PRELOAD on the engine's client\n{out}");
    assert!(!l.contains("create --rm --init"), "the Docker action was created with LD_PRELOAD on the client\n{l}");
    has_all(
        "the output",
        &out,
        &[
            "cert=[line one line two]",
            "the value of LD_PRELOAD has a line break",
            "[job] ctr: failure",
            "[job] act: failure",
        ],
    );
}

/// `--net=none` and `--net=proxy` restrict containers too: the job network is internal, so its containers reach each
/// other and nothing else, and a Docker action outside a job container has no network. With `--net=open` they keep
/// the network.
fn net_restricts_containers() {
    let mut t = T::default();
    let (bin, log) = fake_engine(&mut t);
    let wf = format!(
        r#"on: push
jobs:
  c:
    runs-on: self-hosted
    container: {DIGEST_IMAGE}
    steps:
      - run: echo in the container
  d:
    runs-on: self-hosted
    steps:
      - uses: docker://alpine@sha256:dddddddddddddddddddddddddddddddddddddddddddddddddddddddddddddddd
"#
    );
    let dir = action_repo(&mut t, &wf, &[]);
    for (net, restricted) in [("none", true), ("proxy", true), ("open", false)] {
        let _ = std::fs::remove_file(&log);
        let out = must_run(&dir, 0, &["--container-engine", &bin, "--net", net]);
        let l = read_log(&log);
        let create = l.lines().find(|l| l.starts_with("network create ")).unwrap_or_default();
        let action = l.lines().find(|l| l.starts_with("create --rm --init ")).unwrap_or_default();
        assert_eq!(create.contains(" --internal "), restricted, "--net={net}: {create:?}\n{l}");
        assert_eq!(action.contains(" --network none "), restricted, "--net={net}: {action:?}\n{l}");
        assert_eq!(out.contains("containers have no network"), net == "proxy", "--net={net}:\n{out}");
    }
}

/// Restores the time between SIGTERM and SIGKILL when a test is done.
struct KillGrace;

impl KillGrace {
    fn set(d: Duration) -> KillGrace {
        sandbox::set_kill_grace(d);
        KillGrace
    }
}

impl Drop for KillGrace {
    fn drop(&mut self) {
        sandbox::set_kill_grace(Duration::from_secs(3));
    }
}

/// A Docker action that ignores SIGTERM outlives its `docker start -a` client when the step times out: the container
/// of the action has a name of its own, by which it is created and started, and it is removed by that name after the
/// step.
fn timed_out_docker_action_is_removed() {
    let mut t = T::default();
    let (bin, log) = fake_engine(&mut t);
    t.setenv("FAKE_DOCKER_HANG", "1");
    let _grace = KillGrace::set(Duration::from_millis(200));
    let wf = r#"on: push
jobs:
  j:
    runs-on: self-hosted
    steps:
      - uses: docker://alpine@sha256:dddddddddddddddddddddddddddddddddddddddddddddddddddddddddddddddd
        timeout-minutes: 0.01
      - run: echo never
"#;
    let dir = action_repo(&mut t, wf, &[]);
    let out = must_run(&dir, 1, &["--container-engine", &bin]);
    assert!(out.contains("timed out after 0.01 minutes") && out.contains("echo never: skipped"), "output:\n{out}");
    let l = read_log(&log);
    let create = l.lines().find(|l| l.starts_with("create --rm --init ")).unwrap_or_default();
    let name = create.split(" --name ").nth(1).and_then(|r| r.split(' ').next()).unwrap_or_default();
    assert!(name.starts_with("jactionlint-") && name.ends_with("-action"), "the action has no name: {create:?}\n{l}");
    let start = format!("start -a {name}");
    let pos = |want: &str| l.lines().position(|x| x == want);
    assert!(pos(&start).is_some_and(|p| pos(create).is_some_and(|c| c < p)), "not started after its create\n{l}");
    assert!(l.lines().any(|l| l == format!("rm -f -v {name}")), "the container {name} was not removed\n{l}");
}

/// The same with Docker: no container of the action runs on after its step timed out.
fn timed_out_docker_action_stops_in_docker() {
    // The timeout leaves the container time to start: the engine takes a second or more before the container runs
    // (more on CI), and a step killed before that tests the case below instead.
    docker_action_times_out_in_docker("0.1", true);
}

/// A Docker action whose step times out while its container is still starting leaves no container. With `docker run`
/// as the step, the client could be killed before the engine had created the container: the removal by name found
/// nothing, and the container the engine created after it stayed, in the state "Created", for ever.
fn docker_action_timed_out_while_it_starts_is_removed_in_docker() {
    docker_action_times_out_in_docker("0.005", false);
}

/// The output and the exit status of a Docker action reach the step through `docker start -a`, and `--rm` removes
/// the container that ended by itself.
fn docker_action_output_and_status_in_docker() {
    const IMAGE: &str = "alpine@sha256:69447917796609cfd4bc55d0e4989e311549510ca3c5ee4eb768e25dce5f78bc";
    let docker = |args: &[&str]| Command::new("docker").args(args).output().ok().filter(|o| o.status.success());
    if docker(&["version"]).is_none() {
        super::skip("no Docker");
    }
    if docker(&["image", "inspect", IMAGE]).is_none() && docker(&["pull", IMAGE]).is_none() {
        super::skip(format!("cannot pull {IMAGE}"));
    }
    let mut t = T::default();
    let wf = "on: push\njobs:\n  j:\n    runs-on: self-hosted\n    steps:\n      - uses: ./act\n        with:\n          who: Mona\n";
    let action = format!(
        r#"name: d
inputs:
  who:
    default: nobody
runs:
  using: docker
  image: docker://{IMAGE}
  entrypoint: /bin/sh
  args:
    - -c
    - echo "out $INPUT_WHO"; echo "err $1" >&2; exit 3
    - x
    - two
"#
    );
    let dir = action_repo(&mut t, wf, &[("act/action.yml", &action)]);
    let out = must_run(&dir, 1, &["--container-engine", "docker"]);
    assert!(out.contains("out Mona") && out.contains("err two") && out.contains("exit status 3"), "output:\n{out}");
    let prefix = format!("jactionlint-{}-", std::process::id());
    let ps = docker(&["ps", "-a", "--filter", "label=jactionlint=1", "--format", "{{.Names}}"]).unwrap();
    let left: Vec<String> = String::from_utf8_lossy(&ps.stdout)
        .split_whitespace()
        .filter(|n| n.starts_with(&prefix) && n.ends_with("-action"))
        .map(String::from)
        .collect();
    for n in &left {
        let _ = docker(&["rm", "-f", "-v", n]);
    }
    assert!(left.is_empty(), "the container of the action is left: {left:?}\n{out}");
}

/// Runs a Docker action that ignores SIGTERM with a step timeout of `minutes`, and checks that the step timed out
/// (after the action started, when `started`) and that no container of it is left, running or not.
fn docker_action_times_out_in_docker(minutes: &str, started: bool) {
    const IMAGE: &str = "alpine@sha256:69447917796609cfd4bc55d0e4989e311549510ca3c5ee4eb768e25dce5f78bc";
    let docker = |args: &[&str]| Command::new("docker").args(args).output().ok().filter(|o| o.status.success());
    if docker(&["version"]).is_none() {
        super::skip("no Docker");
    }
    if docker(&["image", "inspect", IMAGE]).is_none() && docker(&["pull", IMAGE]).is_none() {
        super::skip(format!("cannot pull {IMAGE}"));
    }
    // the containers of jactionlint that run this image: the ones from before are not the test's
    let ours = || {
        let ancestor = format!("ancestor={IMAGE}");
        let ps = docker(&["ps", "-a", "-q", "--no-trunc", "--filter", "label=jactionlint=1", "--filter", &ancestor]);
        String::from_utf8_lossy(&ps.unwrap().stdout).split_whitespace().map(String::from).collect::<Vec<_>>()
    };
    let before = ours();
    let mut t = T::default();
    let _grace = KillGrace::set(Duration::from_millis(200));
    let wf = format!(
        r#"on: push
jobs:
  j:
    runs-on: self-hosted
    steps:
      - uses: ./act
        timeout-minutes: {minutes}
"#
    );
    let action = format!(
        r#"name: d
runs:
  using: docker
  image: docker://{IMAGE}
  entrypoint: /bin/sh
  args:
    - -c
    - trap '' TERM; echo started; sleep 600
"#
    );
    let dir = action_repo(&mut t, &wf, &[("act/action.yml", &action)]);
    let out = must_run(&dir, 1, &["--container-engine", "docker"]);
    let timed_out = out.contains(&format!("timed out after {minutes} minutes"));
    assert!(timed_out && (!started || out.contains("started")), "output:\n{out}");
    // a container that the engine was still making when the step ended would show up a moment later
    std::thread::sleep(Duration::from_secs(2));
    let left: Vec<String> = ours().into_iter().filter(|id| !before.contains(id)).collect();
    for id in &left {
        let _ = docker(&["rm", "-f", "-v", id]);
    }
    assert!(left.is_empty(), "a container of the action is left: {left:?}\n{out}");
}

/// The images of Docker actions (`jactionlint-action:<hash>`) that a test builds with Docker, which are removed when
/// the test is done: their tag hashes the path of the action, a temporary directory, so no later run uses them.
struct BuiltImages(Vec<String>);

impl BuiltImages {
    fn new() -> BuiltImages {
        BuiltImages(Self::list())
    }

    fn list() -> Vec<String> {
        let out = Command::new("docker")
            .args(["images", "--filter", "reference=jactionlint-action", "--format", "{{.Repository}}:{{.Tag}}"])
            .output();
        out.map(|o| String::from_utf8_lossy(&o.stdout).split_whitespace().map(String::from).collect())
            .unwrap_or_default()
    }
}

impl Drop for BuiltImages {
    fn drop(&mut self) {
        for img in Self::list().iter().filter(|i| !self.0.contains(i)) {
            let _ = Command::new("docker").args(["rmi", img]).output();
        }
    }
}

/// Whether the tests run as root, for whom a Docker action needs no `chown` after it.
fn runs_as_root() -> bool {
    #[cfg(unix)]
    {
        // SAFETY: getuid has no preconditions
        unsafe { libc::getuid() == 0 }
    }
    #[cfg(not(unix))]
    {
        false
    }
}

/// Restores the deadline of the `chown` after a Docker action when a test is done.
struct ChownTimeout;

impl ChownTimeout {
    fn set(d: Duration) -> ChownTimeout {
        jactionlint_runner::containers::set_chown_timeout(d);
        ChownTimeout
    }
}

impl Drop for ChownTimeout {
    fn drop(&mut self) {
        jactionlint_runner::containers::set_chown_timeout(Duration::from_secs(10 * 60));
    }
}

/// The files root wrote in the mounts of a Docker action go back to the user with the `chown` of the action's image,
/// so it runs with no network whatever `--net` says, with the hardening of the action, and under a deadline after
/// which its container is removed by its name. v2 gave it the network and no deadline.
fn docker_action_chown_is_restricted() {
    if runs_as_root() {
        super::skip("root needs no chown");
    }
    let mut t = T::default();
    let (bin, log) = fake_engine(&mut t);
    t.setenv("FAKE_CHOWN_HANG", "1");
    let _timeout = ChownTimeout::set(Duration::from_millis(300));
    let wf = r#"on: push
jobs:
  j:
    runs-on: self-hosted
    steps:
      - uses: docker://alpine@sha256:dddddddddddddddddddddddddddddddddddddddddddddddddddddddddddddddd
      - run: echo after
"#;
    let dir = action_repo(&mut t, wf, &[]);
    let start = Instant::now();
    let out = must_run(&dir, 0, &["--container-engine", &bin, "--net", "open"]);
    assert!(start.elapsed() < Duration::from_secs(20), "the run waited for the chown: {:?}", start.elapsed());
    assert!(out.contains("after"), "output:\n{out}");
    let l = read_log(&log);
    let chown = l.lines().find(|l| l.contains("--entrypoint chown")).unwrap_or_default();
    for want in
        [" --network none ", " --label jactionlint=1 ", " --cap-drop=ALL ", " --security-opt no-new-privileges "]
    {
        assert!(chown.contains(want), "the chown lacks {want:?}: {chown:?}\n{l}");
    }
    let name = chown.split(" --name ").nth(1).and_then(|r| r.split(' ').next()).unwrap_or_default();
    assert!(name.starts_with("jactionlint-") && name.ends_with("-chown"), "the chown has no name: {chown:?}\n{l}");
    assert!(l.lines().any(|l| l == format!("rm -f -v {name}")), "the container {name} was not removed\n{l}");
}

/// The same with Docker: an image whose `chown` looks for a network finds only the loopback, and a `chown` that
/// ignores SIGTERM and hangs is removed after the deadline.
fn docker_action_chown_is_restricted_in_docker() {
    const IMAGE: &str = "alpine@sha256:69447917796609cfd4bc55d0e4989e311549510ca3c5ee4eb768e25dce5f78bc";
    if runs_as_root() {
        super::skip("root needs no chown");
    }
    let docker = |args: &[&str]| Command::new("docker").args(args).output().ok().filter(|o| o.status.success());
    if docker(&["version"]).is_none() {
        super::skip("no Docker");
    }
    if docker(&["image", "inspect", IMAGE]).is_none() && docker(&["pull", IMAGE]).is_none() {
        super::skip(format!("cannot pull {IMAGE}"));
    }
    let mut t = T::default();
    let _timeout = ChownTimeout::set(Duration::from_secs(5));
    let _images = BuiltImages::new();
    let wf = "on: push\njobs:\n  j:\n    runs-on: self-hosted\n    steps:\n      - uses: ./act\n";
    let action = "name: d\nruns:\n  using: docker\n  image: Dockerfile\n  entrypoint: /bin/true\n";
    let dockerfile = format!("FROM {IMAGE}\nCOPY chown.sh /usr/local/bin/chown\n");
    let chown = "#!/bin/sh\nls /sys/class/net > /github/workspace/chown-net.txt\ntrap '' TERM\nsleep 600\n";
    let dir = action_repo(
        &mut t,
        wf,
        &[("act/action.yml", action), ("act/Dockerfile", &dockerfile), ("act/chown.sh", chown)],
    );
    let start = Instant::now();
    let out = must_run(&dir, 0, &["--container-engine", "docker", "--net", "open", "--in-place"]);
    let took = start.elapsed();
    let prefix = format!("jactionlint-{}-", std::process::id());
    let ps = docker(&["ps", "-a", "--filter", "label=jactionlint=1", "--format", "{{.Names}}"]).unwrap();
    let left: Vec<String> = String::from_utf8_lossy(&ps.stdout)
        .split_whitespace()
        .filter(|n| n.starts_with(&prefix) && n.ends_with("-chown"))
        .map(String::from)
        .collect();
    for n in &left {
        let _ = docker(&["rm", "-f", "-v", n]);
    }
    assert!(left.is_empty(), "the chown container still runs: {left:?}\n{out}");
    assert!(took < Duration::from_secs(120), "the run waited for the chown: {took:?}\n{out}");
    let net = std::fs::read_to_string(dir.join("chown-net.txt")).unwrap_or_else(|e| panic!("{e}\n{out}"));
    assert_eq!(net, "lo\n", "the chown had a network");
}

/// Restores the deadline of the `kill` after a step in the job container when a test is done.
struct ExecKillTimeout;

impl ExecKillTimeout {
    fn set(d: Duration) -> ExecKillTimeout {
        jactionlint_runner::containers::set_exec_kill_timeout(d);
        ExecKillTimeout
    }
}

impl Drop for ExecKillTimeout {
    fn drop(&mut self) {
        jactionlint_runner::containers::set_exec_kill_timeout(Duration::from_secs(60));
    }
}

/// After a step of a container job times out, the image's `kill` stops what the step left in the container. A `kill`
/// that hangs is given up after its deadline: the job goes on, and its container, services and network are removed.
/// v2 waits for it without a deadline.
fn hung_kill_after_a_timed_out_step_still_removes() {
    let mut t = T::default();
    let (bin, log) = fake_engine(&mut t);
    t.setenv("FAKE_KILL_HANG", "1");
    let _grace = KillGrace::set(Duration::from_millis(200));
    let _timeout = ExecKillTimeout::set(Duration::from_millis(300));
    let wf = format!(
        r#"on: push
jobs:
  j:
    runs-on: self-hosted
    container:
      image: {DIGEST_IMAGE}
    services:
      cache:
        image: redis@sha256:bbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbb
    steps:
      - run: sleep 30
        timeout-minutes: 0.01
      - run: echo after
        if: always()
"#
    );
    let dir = action_repo(&mut t, &wf, &[]);
    let start = Instant::now();
    let out = must_run(&dir, 1, &["--container-engine", &bin]);
    assert!(start.elapsed() < Duration::from_secs(20), "the run waited for the kill: {:?}", start.elapsed());
    assert!(out.contains("timed out after 0.01 minutes") && out.contains("after"), "output:\n{out}");
    let l = read_log(&log);
    let job = l
        .lines()
        .find_map(|l| l.split(" --name ").nth(1).and_then(|r| r.split(' ').next()).filter(|n| n.ends_with("-job")))
        .unwrap_or_default()
        .to_string();
    assert!(!job.is_empty(), "no job container\n{l}");
    let pos = |want: &str| l.lines().position(|x| x.starts_with(want));
    let kill = pos(&format!("exec {job} kill -KILL -1"));
    assert!(kill.is_some(), "no kill after the timeout\n{l}");
    let prefix = job.trim_end_matches("-job");
    for want in [format!("rm -f -v {prefix}-svc-cache"), format!("rm -f -v {job}"), format!("network rm {prefix}-net")]
    {
        assert!(pos(&want).is_some_and(|p| Some(p) > kill), "{want:?} not after the kill\n{l}");
    }
}
