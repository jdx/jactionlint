//! `jactionlint run --explain` (explain.go): why the runner skips, refuses or changes something.

use std::io::Write;

/// `RunnerBehaviorVersion`: the behavior of GitHub Actions that the expression evaluator and the runner follow.
pub const RUNNER_BEHAVIOR_VERSION: &str = "1 (the Actions behavior of October 2026)";

/// `reason`.
pub struct Reason {
    pub id: &'static str,
    pub title: &'static str,
    pub text: &'static str,
}

/// `reasons`: the explanations that messages point to.
pub const REASONS: &[Reason] = &[
    Reason {
        id: "sandbox-unavailable",
        title: "The sandbox cannot be applied, so nothing ran",
        text: r#"Every step runs in a sandbox that the operating system enforces (Landlock and seccomp on Linux, Seatbelt on macOS). When the sandbox cannot be applied on this machine, jactionlint run stops before it runs anything, because running a third-party action unisolated would be a silent downgrade.

Check what the machine supports with:  jactionlint run --check-sandbox

Ways forward: upgrade the kernel (Landlock needs Linux 5.13, --net=proxy needs 6.7), run in WSL2 on Windows, use --container where a container engine is installed, or pass --sandbox=off to run without isolation (the steps then get your environment's files and network)."#,
    },
    Reason {
        id: "sandbox-denied",
        title: "A step failed with a permission error",
        text: r#"The sandbox lets a step write only to its workspace copy, its throwaway home, the temp directories, the tool cache and /tmp, and read the system directories, the directories on PATH and the tool installs of mise, asdf, rustup and similar. Everything else, your real home directory first of all (~/.ssh, ~/.aws, ~/.config/gh), is closed.

If the step needs a directory, name it: --allow-read DIR (read and run) or --allow-write DIR (also write). Tools installed under your home that are not on that list, such as a toolchain managed by rustup, usually need --allow-read on their directory and the environment variable that points at it (--pass-env RUSTUP_HOME). --sandbox=off removes the sandbox altogether."#,
    },
    Reason {
        id: "runs-on-other-os",
        title: "A job needs another operating system",
        text: r#"A job runs on this machine when its runs-on label names this machine's operating system (ubuntu-* on Linux, macos-* on macOS, windows-* on Windows) or says nothing about it (self-hosted, custom labels). A cell whose label names another system is skipped, because a Linux script is not a macOS script.

From a Mac or a Windows machine, --container runs the ubuntu-* cells in a Linux container (it needs docker or podman)."#,
    },
    Reason {
        id: "unpinned-action",
        title: "An action is not pinned to a commit",
        text: r#"Running an action executes someone else's code with your secrets, and a tag or a branch can move. jactionlint run therefore runs repository actions and reusable workflows only when they are pinned to a full 40-character commit SHA.

--trust-actions resolves the tag or branch now, prints the commit it chose, and runs that commit."#,
    },
    Reason {
        id: "unpinned-image",
        title: "A container image is not pinned by digest",
        text: r#"Pulling an image runs someone else's code, so images must be pinned by digest (name@sha256:...), like actions are pinned by commit.

--trust-images (or --trust-actions) pulls an image by its tag anyway. Each pull is printed before it happens."#,
    },
    Reason {
        id: "container-option-refused",
        title: "A container option was refused",
        text: r#"The options: string of a container or service is not passed to the container engine as it is. It is checked against a list of options that limit resources, set health checks and users. Options that would widen access (--privileged, --cap-add, -v or --mount of a host path, --network host, --pid, --device, --security-opt, -p) are refused, and so are options that are not on the list. -e NAME (or --env NAME) without =VALUE is refused too: the container engine would copy NAME from the environment of jactionlint, which holds what the job is not given.

--unsafe-container-options passes the string through unchanged."#,
    },
    Reason {
        id: "no-container-engine",
        title: "A job or step needs a container engine",
        text: r#"container:, services: and Docker actions need docker or podman, and so does --container. Without an engine (or with --no-containers) only the jobs and steps that need one are skipped; everything else runs.

--container-engine picks docker or podman when both are installed."#,
    },
    Reason {
        id: "container-mount-invisible",
        title: "The container cannot see the run directory",
        text: r#"jactionlint mounts the workspace copy, the home directory and the temp directory of the job into the container at the same paths as on this machine. That works when the container engine runs on this machine. A remote engine (DOCKER_HOST over tcp or ssh), or one in another file system namespace, cannot see those directories, and the job stops with this message instead of failing in its first step.

Use an engine on this machine, or run without containers."#,
    },
    Reason {
        id: "dynamic-matrix",
        title: "A matrix is known only at run time",
        text: r#"A matrix that is built from the output of another job (fromJSON(needs.setup.outputs.matrix)) cannot be expanded before that job has run, so --list cannot show its cells. jactionlint run expands it when its turn comes."#,
    },
    Reason {
        id: "github-env-refused",
        title: "A variable was refused in GITHUB_ENV or GITHUB_PATH",
        text: r#"A step can export environment variables and PATH entries to the later steps of its job through the files GITHUB_ENV and GITHUB_PATH. Variables that change what code a program loads (NODE_OPTIONS, LD_PRELOAD, LD_LIBRARY_PATH, DYLD_*, BASH_ENV, ENV, PYTHONPATH, ...) are refused, and a PATH entry must be a directory that a step may run programs from, because both would let one step change what the next one executes.

Set such a variable in the env: of the step that needs it instead."#,
    },
    Reason {
        id: "set-env-disabled",
        title: "The set-env and add-path commands are disabled",
        text: r#"The workflow commands ::set-env:: and ::add-path:: are disabled on GitHub too, because they allowed environment injection. Write to the files $GITHUB_ENV and $GITHUB_PATH instead."#,
    },
    Reason {
        id: "secret-unset",
        title: "A secret was not supplied",
        text: r#"jactionlint run injects no token. secrets.NAME is empty unless you pass --secret NAME=VALUE or --secret-file. Supplied secrets are hidden as *** in all output."#,
    },
    Reason {
        id: "net-proxy-refused",
        title: "A host was refused by --net=proxy",
        text: r#"With --net=proxy a step can connect only to the runner's proxy, which lets through GitHub and the common package registries and refuses everything else. Tools that ignore HTTP_PROXY fail, which is the point.

--learn runs with nothing refused and prints the hosts the steps contacted; --allow-net host,host adds hosts to the list."#,
    },
    Reason {
        id: "windows",
        title: "Steps do not run natively on Windows yet",
        text: r#"The sandbox has no Windows backend yet, so jactionlint run refuses to run steps there. Run it in WSL2, where the Linux sandbox applies, or pass --sandbox=off to run without isolation."#,
    },
];

fn reason_by_id(id: &str) -> Option<&'static Reason> {
    REASONS.iter().find(|r| r.id == id)
}

/// `explainRef`: the pointer that messages carry to an explanation.
pub fn explain_ref(id: &str) -> String {
    format!(" (jactionlint run --explain {id})")
}

/// `explain`: implements `run --explain [ID]`.
pub fn explain(w: &mut dyn Write, id: &str) -> i32 {
    if id.is_empty() || id == "list" {
        let mut ids: Vec<&str> = REASONS.iter().map(|r| r.id).collect();
        ids.sort();
        let _ = writeln!(w, "Reasons that jactionlint run explains (jactionlint run --explain ID):");
        for id in ids {
            let _ = writeln!(w, "  {id:<28} {}", reason_by_id(id).map_or("", |r| r.title));
        }
        return crate::cli::EXIT_OK;
    }
    let Some(r) = reason_by_id(&crate::util::lower(id)) else {
        let _ = writeln!(
            w,
            "no explanation named {}; run jactionlint run --explain to list them",
            jactionlint_core::gofmt::go_quote(id)
        );
        return crate::cli::EXIT_USAGE;
    };
    let _ = write!(w, "{}: {}\n\n{}\n", r.id, r.title, r.text);
    crate::cli::EXIT_OK
}

#[cfg(test)]
mod tests {
    use super::*;

    /// `TestEveryExplainRefHasAnExplanation`: every `explain_ref("id")` of the crate names a reason, and every reason
    /// is complete.
    #[test]
    fn every_explain_ref_has_an_explanation() {
        let re = regex::Regex::new(r#"explain_ref\("([a-z-]+)"\)"#).unwrap();
        let mut found = 0;
        let mut stack = vec![std::path::PathBuf::from(concat!(env!("CARGO_MANIFEST_DIR"), "/src"))];
        while let Some(d) = stack.pop() {
            for e in std::fs::read_dir(&d).unwrap().flatten() {
                let p = e.path();
                if p.is_dir() {
                    stack.push(p);
                    continue;
                }
                if p.extension().is_none_or(|x| x != "rs") || p.ends_with("explain.rs") {
                    continue;
                }
                let src = std::fs::read_to_string(&p).unwrap();
                for m in re.captures_iter(&src) {
                    found += 1;
                    assert!(
                        reason_by_id(&m[1]).is_some(),
                        "{} points at the explanation {:?}, which does not exist",
                        p.display(),
                        &m[1]
                    );
                }
            }
        }
        assert!(found >= 8, "only {found} messages point at an explanation");
        let id = regex::Regex::new("^[a-z-]+$").unwrap();
        for r in REASONS {
            assert!(!r.title.is_empty() && r.text.len() >= 40 && id.is_match(r.id), "reason {:?} is incomplete", r.id);
        }
    }

    /// `TestExplainCommand`, the part without the command line.
    #[test]
    fn explain_command() {
        let mut out = Vec::new();
        assert_eq!(explain(&mut out, ""), crate::cli::EXIT_OK);
        let s = String::from_utf8_lossy(&out);
        assert!(s.contains("sandbox-denied") && s.contains("unpinned-action"), "list: {s}");
        let mut out = Vec::new();
        assert_eq!(explain(&mut out, "UNPINNED-ACTION"), crate::cli::EXIT_OK);
        assert!(String::from_utf8_lossy(&out).contains("--trust-actions"));
        assert_eq!(explain(&mut Vec::new(), "nope"), crate::cli::EXIT_USAGE);
        let run = |args: &[&str]| {
            let out = std::sync::Arc::new(std::sync::Mutex::new(Vec::<u8>::new()));
            let err = std::sync::Arc::new(std::sync::Mutex::new(Vec::<u8>::new()));
            let args: Vec<String> = args.iter().map(|s| s.to_string()).collect();
            let code = crate::cli::main(&args, out.clone(), err, &|_, _, _| true);
            let o = String::from_utf8_lossy(&out.lock().unwrap()).into_owned();
            (code, o)
        };
        let (code, o) = run(&["--explain", "sandbox-denied"]);
        assert!(code == crate::cli::EXIT_OK && o.contains("--allow-write"), "flag: {code} {o}");
        let (code, o) = run(&["--version"]);
        assert!(code == crate::cli::EXIT_OK && o.contains("runner behavior"), "version: {code} {o}");
    }
}
