//! The tests of the shims of `jactionlint run` in internal/runner/actions_test.go that run whole workflows:
//! `TestArtifactsAndCheckoutShim`, `TestCacheShim` and `TestCacheShimRefusesPoisonedArchive`. They run the binary,
//! because the sandbox starts it again as its helper, and they are skipped where v2 skips them: on Windows, where steps
//! do not run, and where the sandbox is not available.
#![cfg(unix)]
// `jactionlint run`, through the binary, which needs both features
#![cfg(all(feature = "run", feature = "http"))]

mod common;

use std::path::{Path, PathBuf};

use jactionlint_runner::archive::{GzWriter, Header, TYPE_REG, TarWriter};
use jactionlint_runner::cache::Store;
use jactionlint_runner::contexts::{Inputs, github_context, read_repo_info};
use sha2::{Digest, Sha256};

use common::run::{HomeRepo, action_repo, assert_has};

/// `TestArtifactsAndCheckoutShim`.
#[test]
fn artifacts_and_checkout_shim() {
    let wf = r#"on: push
jobs:
  produce:
    runs-on: self-hosted
    steps:
      - uses: actions/checkout@3d3c42e5aac5ba805825da76410c181273ba90b1
      - run: |
          mkdir -p dist/sub
          echo one > dist/a.txt
          echo two > dist/sub/b.txt
          echo hidden > dist/.secret
          ln -s /etc/passwd dist/link
          test -f tracked.txt
      - uses: actions/upload-artifact@v4
        with:
          name: bundle
          path: |
            dist/
            !dist/sub/skip
      - uses: actions/upload-artifact@v4
        with:
          name: bundle
          path: dist/a.txt
        continue-on-error: true
  consume:
    needs: produce
    runs-on: self-hosted
    steps:
      - uses: actions/download-artifact@v4
        with:
          name: bundle
          path: got
      - run: |
          find got -type f | sort
          cat got/sub/b.txt
      - uses: actions/download-artifact@v4
        with:
          name: missing
        continue-on-error: true
"#;
    let Some(r) = action_repo(wf, &[]) else { return };
    let out = r.must_run(0, &[]);
    assert_has(
        &out,
        &[
            "actions/checkout is replaced by the workspace copy",
            "uploaded artifact \"bundle\": 2 file(s)",
            "warning: 1 symbolic link(s) were not uploaded",
            "already exists",
            "got/a.txt",
            "got/sub/b.txt",
            "two",
            "artifact not found for name: missing",
            "artifacts kept in .jactionlint/artifacts/",
        ],
        "output",
    );
    assert!(!out.contains(".secret") && !out.contains("link\n"), "hidden file or link uploaded:\n{out}");
    let kept: Vec<PathBuf> = std::fs::read_dir(r.dir.join(".jactionlint/artifacts"))
        .unwrap()
        .filter_map(|e| e.ok())
        .map(|e| e.path().join("bundle/a.txt"))
        .filter(|p| p.is_file())
        .collect();
    assert_eq!(kept.len(), 1, "artifact not kept: {kept:?}");
}

/// File names that are not UTF-8 (legal on Unix) go through an upload and a download with their bytes, as in v2,
/// and two such names with the same text stay two files.
// Linux only: APFS on macOS refuses a name that is not UTF-8.
#[cfg(target_os = "linux")]
#[test]
fn artifact_names_that_are_not_utf8() {
    let wf = r#"on: push
jobs:
  produce:
    runs-on: self-hosted
    steps:
      - run: |
          d="dist/$(printf 'd\377')"
          mkdir -p "$d"
          printf one > "dist/$(printf 'caf\351.txt')"
          printf two > "dist/$(printf 'caf\350.txt')"
          printf three > "$d/$(printf 'caf\351.txt')"
      - uses: actions/upload-artifact@v4
        with:
          name: raw
          path: dist/
  consume:
    needs: produce
    runs-on: self-hosted
    steps:
      - uses: actions/download-artifact@v4
        with:
          name: raw
          path: got
      - run: |
          echo "got: $(cat "got/$(printf 'caf\351.txt')")-$(cat "got/$(printf 'caf\350.txt')")-$(cat "got/$(printf 'd\377')/$(printf 'caf\351.txt')")"
"#;
    let Some(r) = action_repo(wf, &[]) else { return };
    let out = r.must_run(0, &[]);
    assert_has(&out, &["uploaded artifact \"raw\": 3 file(s), 11 bytes", "got: one-two-three"], "output");
}

/// An artifact named "." or ".." would be the directory of the artifacts or the run directory, which overwrite: true
/// deletes.
#[test]
fn artifact_names_dot_and_dot_dot_are_refused() {
    let wf = r#"on: push
jobs:
  j:
    runs-on: self-hosted
    steps:
      - run: echo one > a.txt
      - uses: actions/upload-artifact@v4
        with:
          name: keep
          path: a.txt
      - uses: actions/upload-artifact@v4
        with:
          name: ..
          path: a.txt
          overwrite: true
        continue-on-error: true
      - uses: actions/upload-artifact@v4
        with:
          name: .
          path: a.txt
          overwrite: true
        continue-on-error: true
"#;
    let Some(r) = action_repo(wf, &[]) else { return };
    let out = r.must_run(0, &[]);
    assert_has(
        &out,
        &[
            "uploaded artifact \"keep\"",
            "the artifact name \"..\" is not allowed",
            "the artifact name \".\" is not allowed",
        ],
        "output",
    );
    let kept: Vec<PathBuf> = std::fs::read_dir(r.dir.join(".jactionlint/artifacts"))
        .unwrap()
        .filter_map(|e| e.ok())
        .map(|e| e.path().join("keep/a.txt"))
        .filter(|p| p.is_file())
        .collect();
    assert_eq!(kept.len(), 1, "artifact deleted: {kept:?}\n{out}");
}

const CACHE_WF: &str = r#"on: push
jobs:
  j:
    runs-on: self-hosted
    steps:
      - id: c
        uses: actions/cache@v4
        with:
          path: |
            ~/.cache/demo
            build/out
            !build/out/skip.txt
          key: demo-os-1
          restore-keys: |
            demo-os-
            demo-
      - run: |
          echo "hit=${{ steps.c.outputs.cache-hit }} primary=${{ steps.c.outputs.cache-primary-key }} matched=${{ steps.c.outputs.cache-matched-key }}"
          if [ -f "$HOME/.cache/demo/stamp" ]; then echo "restored stamp: $(cat "$HOME/.cache/demo/stamp")"; fi
          mkdir -p "$HOME/.cache/demo" build/out
          echo "from-run-${RUN_NO:-1}" > "$HOME/.cache/demo/stamp"
          echo keep > build/out/keep.txt
          echo skip > build/out/skip.txt
"#;

/// `TestCacheShim`.
#[test]
fn cache_shim() {
    let Some(r) = action_repo(CACHE_WF, &[]) else { return };
    let shim = ["--shim", "actions/cache"];
    let out = r.must_run(0, &shim);
    assert_has(
        &out,
        &[
            "cache not found for input keys: demo-os-1, demo-os-, demo-",
            "hit= primary=demo-os-1",
            "[post step 1] Post Cache",
            "cache saved with key: demo-os-1",
        ],
        "first run",
    );
    let out = r.must_run(0, &shim);
    assert_has(
        &out,
        &[
            "cache restored from key: demo-os-1",
            "hit=true primary=demo-os-1 matched=demo-os-1",
            "restored stamp: from-run-1",
            "cache hit on the primary key, not saving",
        ],
        "second run",
    );
    // a new key restores the previous one by prefix and saves under the new key
    r.set_workflow(&CACHE_WF.replace("demo-os-1", "demo-os-2"));
    let out = r.must_run(0, &shim);
    assert_has(
        &out,
        &[
            "cache restored from key: demo-os-1",
            "hit=false primary=demo-os-2 matched=demo-os-1",
            "cache saved with key: demo-os-2",
        ],
        "prefix run",
    );
    // --cache=read-only restores but never saves; --cache=off does neither
    r.set_workflow(&CACHE_WF.replace("demo-os-1", "demo-os-3"));
    let out = r.must_run(0, &["--shim", "actions/cache", "--cache=read-only"]);
    assert!(!out.contains("cache saved") && out.contains("read-only, not saving"), "read-only run saved:\n{out}");
    let out = r.must_run(0, &["--shim", "actions/cache", "--cache=off"]);
    assert!(out.contains("the cache is off") && !out.contains("cache restored"), "--cache=off:\n{out}");
    let out = r.must_run(0, &["--shim", "actions/cache", "--no-cache"]);
    assert!(out.contains("the cache is off"), "--no-cache:\n{out}");
}

/// `TestCacheShimRefusesPoisonedArchive`.
#[test]
fn cache_shim_refuses_poisoned_archive() {
    let wf = r#"on: push
jobs:
  j:
    runs-on: self-hosted
    steps:
      - uses: actions/cache/restore@v4
        with:
          path: poisoned
          key: poisoned-key
      - run: echo after
"#;
    let Some(r) = action_repo(wf, &[]) else { return };
    let home = std::env::var("HOME").unwrap();
    let victim = format!("{home}/.jactionlint-poison-victim-{}", std::process::id());
    let _ = std::fs::remove_file(&victim);
    // the version that the shim computes for the path (newCachePlan)
    let version: String =
        Sha256::digest(b"poisoned|gzip|jactionlint-shim-1").iter().map(|b| format!("{b:02x}")).collect();
    let escape = r.dir.parent().unwrap().join("escape");
    for (name, entry) in
        [("absolute", format!("a/{victim}")), ("dotdot", "w/../../../escape".to_string()), ("prefix", victim.clone())]
    {
        let mut tw = TarWriter::new(GzWriter::new(Vec::new()));
        let h = Header { name: entry, typeflag: TYPE_REG, mode: 0o644, size: 1, ..Header::default() };
        tw.write_header(&h).unwrap();
        std::io::Write::write_all(&mut tw, b"x").unwrap();
        let archive = tw.finish().unwrap().finish().unwrap();
        seed_cache(&r, "poisoned-key", &version, &archive);
        let out = r.must_run(1, &["--shim", "actions/cache"]);
        assert!(
            out.contains("outside the workspace and the home directory") || out.contains("resolves outside"),
            "{name}: the poisoned archive was not refused:\n{out}"
        );
        let victim_written = Path::new(&victim).exists();
        let _ = std::fs::remove_file(&victim);
        assert!(!victim_written, "{name}: a poisoned cache wrote outside the allowed directories");
        assert!(!escape.exists(), "{name}: a poisoned cache escaped with ..");
    }
}

/// `seedCache`: puts an archive into the cache store of the repository, as an earlier run would have.
fn seed_cache(r: &HomeRepo, key: &str, version: &str, archive: &[u8]) {
    let repo = read_repo_info(&r.dir.to_string_lossy());
    let id = jactionlint_runner::engine::sanitize_name(&format!("{}-{}", repo.owner, repo.name));
    let st = Store::open(r.state.join("cache").join(id)).unwrap();
    let gh = github_context(&Inputs { repo, ..Inputs::default() });
    let r#ref = jactionlint_runner::value::get_str(&gh, "ref");
    if !st.list().unwrap().is_empty() {
        st.remove("*").unwrap();
    }
    let p = st.reserve(&r#ref, key, version).unwrap();
    std::fs::write(&p.path, archive).unwrap();
    st.commit(&p, -1).unwrap();
}
