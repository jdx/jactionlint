//! `TestGoldenTranscripts` of v2: runs the workflows of tests/data/run in the real sandbox and compares what is
//! printed with the transcripts next to them, which v2 wrote. It runs the binary, because the sandbox starts it again
//! as its helper, and is skipped where v2 skipped it. `JACTIONLINT_UPDATE_GOLDEN=1` writes the transcripts again
//! (review the diff: they were v2's output).
#![cfg(unix)]
// `jactionlint run`, through the binary, which needs both features
#![cfg(all(feature = "run", feature = "http"))]

mod common;

use std::path::Path;
use std::process::Command;

use common::run::cannot_run_steps;

/// `normalize`: removes what differs between machines from a transcript.
fn normalize(s: &str, repo: &str, home: &str, state: &str) -> String {
    let mut s = s.replace("\r\n", "\n").replace(state, "<STATE>");
    if std::path::Path::new(repo).exists() {
        s = s.replace(&*common::canonical(std::path::Path::new(repo)).to_string_lossy(), "<REPO>");
    }
    s = s.replace(repo, "<REPO>").replace(home, "<HOME>");
    let s = regex::Regex::new(r"<STATE>/home/[^/]+/home").unwrap().replace_all(&s, "<FAKEHOME>").into_owned();
    regex::Regex::new(r"<REPO>/\.jactionlint/run/[0-9-]+/jobs/\d+").unwrap().replace_all(&s, "<RUN>").into_owned()
}

/// The `# args:` and `# exit:` lines of a workflow.
fn header(src: &str) -> (Vec<String>, i32) {
    let (mut args, mut exit) = (Vec::new(), 0);
    for line in src.split('\n') {
        if let Some(a) = line.strip_prefix("# args:") {
            args = a.split_whitespace().map(str::to_string).collect();
        } else if let Some(e) = line.strip_prefix("# exit:") {
            exit = e.trim().parse().unwrap();
        }
    }
    (args, exit)
}

#[test]
fn golden_transcripts() {
    if let Some(why) = cannot_run_steps() {
        eprintln!("skipped: {why}");
        return;
    }
    let testdata = Path::new(env!("CARGO_MANIFEST_DIR")).join("tests/data/run");
    let mut files: Vec<_> = std::fs::read_dir(&testdata)
        .unwrap()
        .flatten()
        .map(|e| e.path())
        .filter(|p| p.extension().is_some_and(|x| x == "yml"))
        .collect();
    files.sort();
    assert!(!files.is_empty(), "no workflows");
    let home = std::env::var("HOME").unwrap();
    let mut failed = Vec::new();
    for file in files {
        let name = file.file_stem().unwrap().to_string_lossy().into_owned();
        if name.ends_with("_linux") && !cfg!(target_os = "linux") {
            eprintln!("{name}: skipped, this transcript uses /proc");
            continue;
        }
        let src = std::fs::read_to_string(&file).unwrap();
        let (args, want_exit) = header(&src);
        let secret_file = format!("{home}/.jactionlint-golden-secret");
        std::fs::write(&secret_file, "secret").unwrap();
        // Not under /tmp: the sandbox lets steps write there, so a repository in it would be writable.
        let base = format!("{home}/.jactionlint-golden-{}-{name}", std::process::id());
        let dir = format!("{base}/repo");
        let state = format!("{base}/state");
        let wf = format!("{dir}/.github/workflows");
        std::fs::create_dir_all(&wf).unwrap();
        std::fs::create_dir(format!("{dir}/.git")).unwrap();
        std::fs::write(format!("{wf}/{name}.yml"), &src).unwrap();
        std::fs::write(format!("{dir}/README.md"), "hi\n").unwrap();
        std::fs::create_dir_all(format!("{dir}/sub")).unwrap();
        std::fs::write(format!("{dir}/sub/.keep"), "").unwrap();

        let out = Command::new(env!("CARGO_BIN_EXE_jactionlint"))
            .args(["run", "-C", &dir, &name, "--no-lint"])
            .args(&args)
            .env("JACTIONLINT_CACHE_DIR", &state)
            .env("REAL_HOME_FILE", &secret_file)
            .env("AWS_SECRET_ACCESS_KEY", "leaked-aws")
            .env("SSH_AUTH_SOCK", "/tmp/leaked-agent")
            .env("GITHUB_TOKEN", "leaked-token")
            .stdin(std::process::Stdio::null())
            .output()
            .unwrap();
        let _ = std::fs::remove_file(&secret_file);
        let (stdout, stderr) = (String::from_utf8_lossy(&out.stdout), String::from_utf8_lossy(&out.stderr));
        let got = normalize(&stdout, &dir, &home, &state) + &normalize(&stderr, &dir, &home, &state);
        let _ = std::fs::remove_dir_all(&base);
        if std::env::var_os("JACTIONLINT_UPDATE_GOLDEN").is_some() && out.status.code() == Some(want_exit) {
            std::fs::write(file.with_extension("golden"), &got).unwrap();
            continue;
        }
        let want = std::fs::read_to_string(file.with_extension("golden")).unwrap().replace("\r\n", "\n");
        if out.status.code() != Some(want_exit) {
            failed.push(format!("{name}: exit {:?}, want {want_exit}\n{got}", out.status.code()));
        } else if got != want {
            failed.push(format!("{name}: transcript differs\n--- got ---\n{got}\n--- want ---\n{want}"));
        }
    }
    assert!(failed.is_empty(), "{}", failed.join("\n"));
}
