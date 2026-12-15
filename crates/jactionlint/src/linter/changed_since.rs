//! The port of changed_since.go: `--changed-since` reports only the findings in what changed since a revision, so that
//! a check of a pull request shows the findings of the lines of the diff and not the ones the repository already had.
//!
//! It is a filter of what is shown. The checks run as always over every file and over the whole call graph, so a
//! finding that depends on a caller, a callee or another file is the one a full run reports, and the baseline is
//! applied first. What changed is what git says changed between the merge base of the revision and HEAD and the
//! working tree: committed, staged and unstaged changes of tracked files, and every line of a file that is not tracked
//! and not ignored. A deleted block marks the lines on both sides of the place it was. A moved file counts as new.

use std::collections::{BTreeMap, HashMap, HashSet};
use std::sync::{Arc, LazyLock, Mutex};

use jactionlint_config::gopath;
use jactionlint_core::gofmt::go_quote;
use jactionlint_workflow::git::git_read_command;
use regex::Regex;

use super::{LintError, Linter};
use crate::format::{ChangedInfo, FileResult};

/// `ChangedScope`: how much of a changed file is shown.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum ChangedScope {
    /// The findings on the changed lines (the default).
    Lines,
    /// Every finding of a file that changed.
    Files,
}

impl ChangedScope {
    /// `ParseChangedScope`: the value of `--changed-scope`.
    pub fn parse(s: &str) -> Result<ChangedScope, String> {
        match s {
            "" | "lines" => Ok(ChangedScope::Lines),
            "files" => Ok(ChangedScope::Files),
            _ => Err(format!(
                "invalid value {} for --changed-scope. available values are \"lines\" and \"files\"",
                go_quote(s)
            )),
        }
    }

    pub fn as_str(self) -> &'static str {
        match self {
            ChangedScope::Lines => "lines",
            ChangedScope::Files => "files",
        }
    }
}

/// `changedLines`: the lines of a file that changed: all of them, or the ranges (1-based, both ends included).
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct ChangedLines {
    pub all: bool,
    pub ranges: Vec<(i64, i64)>,
}

impl ChangedLines {
    /// `touches`: a line of the region from `from` to `to` changed.
    pub fn touches(&self, from: i64, to: i64) -> bool {
        if self.all {
            return true;
        }
        let to = to.max(from);
        self.ranges.iter().any(|&(a, b)| from <= b && a <= to)
    }
}

/// `changedState`: what git said about one repository.
type ChangedState = Result<Arc<HashMap<String, ChangedLines>>, String>;

/// `changedFilter`: the state of `--changed-since` in a linter.
pub struct ChangedFilter {
    rev: String,
    scope: ChangedScope,
    inner: Mutex<FilterState>,
}

#[derive(Default)]
struct FilterState {
    /// What git said, by the root of the repository.
    states: HashMap<String, ChangedState>,
    /// The ID and the message of the findings that were left out.
    hidden: Vec<(String, String)>,
    /// The keys of the shared findings of which a copy is shown.
    shown_shared: HashSet<(String, String)>,
    err: Option<String>,
}

impl ChangedFilter {
    pub fn new(rev: &str, scope: ChangedScope) -> ChangedFilter {
        ChangedFilter { rev: rev.to_string(), scope, inner: Mutex::default() }
    }

    /// The start of a run: what git said, the error and the hidden findings of the previous run are dropped, so that a
    /// linter used again asks git about the files as they are now.
    pub(crate) fn begin_run(&self) {
        *self.inner.lock().unwrap() = FilterState::default();
    }

    /// `stateFor`: what git says about the repository at the root, asked once in a run.
    fn state_for(&self, root: &str) -> ChangedState {
        let mut s = self.inner.lock().unwrap();
        if let Some(st) = s.states.get(root) {
            return st.clone();
        }
        let st = read_changed_files(root, &self.rev).map(Arc::new);
        s.states.insert(root.to_string(), st.clone());
        st
    }
}

/// `outsideRoot`: a relative path leaves the root. A name that only starts with two dots is a path in it.
fn outside_root(rel: &str) -> bool {
    rel == ".." || rel.starts_with(&format!("..{}", std::path::MAIN_SEPARATOR))
}

impl Linter {
    /// `changedInfo`: what the filter did, `None` when `--changed-since` is off. A finding which every use of a local
    /// action reports is one finding in a full run: it is hidden once when no copy of it is shown, and not at all when
    /// one is.
    pub(crate) fn changed_info(&self) -> Option<ChangedInfo> {
        let c = self.changed.as_ref()?;
        let st = c.inner.lock().unwrap();
        let shared = self.shared.lock().unwrap();
        let mut counted = HashSet::new();
        let mut hidden = 0;
        for k in &st.hidden {
            if shared.contains(k) && (st.shown_shared.contains(k) || !counted.insert(k)) {
                continue;
            }
            hidden += 1;
        }
        Some(ChangedInfo { since: c.rev.clone(), scope: c.scope.as_str().to_string(), hidden })
    }

    /// `changedError`: why `--changed-since` could not be applied (git is missing, the revision is unknown, the
    /// history has no merge base). The run fails instead of showing everything.
    pub(crate) fn changed_error(&self) -> Result<(), LintError> {
        let Some(c) = &self.changed else { return Ok(()) };
        match &c.inner.lock().unwrap().err {
            Some(e) => Err(LintError::new(e.clone())),
            None => Ok(()),
        }
    }

    /// `filterChanged`: moves the findings outside what changed out of the results. A result that is not about a file
    /// of a repository (stdin) and the results of the baseline files keep everything.
    pub(crate) fn filter_changed(&self, mut results: Vec<FileResult>) -> Vec<FileResult> {
        let Some(c) = &self.changed else { return results };
        if self.baseline.writing.load(std::sync::atomic::Ordering::SeqCst) {
            return results; // the baseline records every finding
        }
        for r in results.iter_mut() {
            if r.baseline_file || r.file.is_empty() || r.file == self.stdin {
                continue;
            }
            let abs = self.abs_file_path(&r.file);
            if std::fs::metadata(&abs).is_err() {
                continue; // content that is not a file on disk: nothing says what changed in it
            }
            let Ok(Some(p)) = self.project_at(&abs) else {
                continue; // not in a repository: git has no answer, and showing a finding is the safe side
            };
            let root = crate::project::abs_path(p.root_dir());
            let Some(rel) = gopath::rel(&root, &abs) else { continue };
            if outside_root(&rel) {
                continue;
            }
            let files = match c.state_for(&root) {
                Ok(f) => f,
                Err(e) => {
                    let mut st = c.inner.lock().unwrap();
                    if st.err.is_none() {
                        st.err = Some(e);
                    }
                    continue;
                }
            };
            let lines = files.get(&rel.replace(std::path::MAIN_SEPARATOR, "/"));
            let (kept, hidden): (Vec<_>, Vec<_>) = std::mem::take(&mut r.errs).into_iter().partition(|e| {
                lines.is_some_and(|l| {
                    c.scope == ChangedScope::Files || e.line == 0 || l.touches(e.line as i64, e.end_line as i64)
                })
            });
            r.errs = kept;
            let shared = self.shared.lock().unwrap();
            let mut st = c.inner.lock().unwrap();
            for e in &r.errs {
                let k = (e.id.clone(), e.message.clone());
                if shared.contains(&k) {
                    st.shown_shared.insert(k);
                }
            }
            st.hidden.extend(hidden.into_iter().map(|e| (e.id, e.message)));
        }
        results
    }

    /// `reportChangedNote`: how many findings `--changed-since` left out, on the log of the text format.
    pub(crate) fn report_changed_note(&self) {
        if !self.printer.is_text() {
            return;
        }
        let Some(info) = self.changed_info() else { return };
        if info.hidden == 0 {
            return;
        }
        let what = if info.scope == ChangedScope::Files.as_str() {
            "in files that did not change"
        } else {
            "outside the changed lines"
        };
        self.log_out.write_str(&format!(
            "note: {} finding(s) {what} since {} are not shown (--changed-since)\n",
            info.hidden, info.since
        ));
    }
}

/// `gitOutput`: runs git in the directory and returns its standard output.
fn git_output(root: &str, args: &[&str]) -> Result<Vec<u8>, String> {
    // A git found relative to the current directory is not run, and is missing as in v2 (`exec.ErrDot` is an
    // `*exec.Error`, as a missing git is): the lookup of `git_read_command` refuses it with `NotFound`.
    // v2 gives each git command 60 seconds
    let deadline = std::time::Instant::now() + std::time::Duration::from_secs(60);
    let out = match git_read_command(root, args)
        .and_then(|mut cmd| jactionlint_workflow::git::output_until(&mut cmd, deadline))
    {
        Ok(o) => o,
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => {
            return Err("--changed-since needs git, which was not found".to_string());
        }
        Err(e) => return Err(format!("git {}: {}", args.join(" "), gopath::errno_text(&e))),
    };
    if !out.status.success() {
        let status = match out.status.code() {
            Some(c) => format!("exit status {c}"),
            None => "signal: killed".to_string(),
        };
        return Err(format!("git {}: {status}: {}", args.join(" "), String::from_utf8_lossy(&out.stderr).trim()));
    }
    Ok(out.stdout)
}

/// `readChangedFiles`: asks git which lines changed since the merge base of the revision and HEAD in the repository.
fn read_changed_files(root: &str, rev: &str) -> Result<HashMap<String, ChangedLines>, String> {
    if rev.starts_with('-') {
        return Err(format!("invalid revision {} for --changed-since", go_quote(rev)));
    }
    let commit = format!("{rev}^{{commit}}");
    if git_output(root, &["rev-parse", "--verify", "--quiet", &commit]).is_err() {
        return Err(format!(
            "--changed-since: git does not know the revision {} in {root}. fetch it (a shallow clone needs more history, for example fetch-depth: 0 of actions/checkout) or name another one",
            go_quote(rev)
        ));
    }
    let base = git_output(root, &["merge-base", rev, "HEAD"]).map_err(|_| {
        format!(
            "--changed-since: git found no merge base of {} and HEAD in {root}. fetch more history (fetch-depth: 0 of actions/checkout)",
            go_quote(rev)
        )
    })?;
    let base = String::from_utf8_lossy(&base).trim().to_string();
    // --relative: the paths are those of root, whatever the top of the work tree of git is
    let diff = git_output(
        root,
        &[
            "diff",
            "--relative",
            "--no-color",
            "--no-ext-diff",
            "--no-textconv",
            "--no-renames",
            "--src-prefix=a/",
            "--dst-prefix=b/",
            "-U0",
            &base,
            "--",
        ],
    )
    .map_err(|e| format!("--changed-since: {e}"))?;
    let mut files = parse_changed_diff(&String::from_utf8_lossy(&diff));
    let untracked = git_output(root, &["ls-files", "-z", "--others", "--exclude-standard"])
        .map_err(|e| format!("--changed-since: {e}"))?;
    for f in String::from_utf8_lossy(&untracked).split('\0') {
        if !f.is_empty() {
            files.insert(f.replace(std::path::MAIN_SEPARATOR, "/"), ChangedLines { all: true, ranges: Vec::new() });
        }
    }
    Ok(files.into_iter().collect())
}

static RE_HUNK: LazyLock<Regex> =
    LazyLock::new(|| Regex::new(r"^@@ -[0-9]+(?:,([0-9]+))? \+([0-9]+)(?:,([0-9]+))? @@").unwrap());

/// `strconv.Atoi` of digits, which saturate where Go's value would be out of range.
fn atoi(s: &str) -> i64 {
    s.parse().unwrap_or(i64::MAX)
}

/// `parseChangedDiff`: reads the output of `git diff -U0`, the new side of each hunk. A new file has one hunk of all
/// of its lines; a deleted file is not there. A hunk that only deletes marks the lines on both sides of the place.
///
/// The lines of a hunk are counted, so that a line of the file that starts with "++ " or "diff --git" is a line of the
/// hunk and not the header of another file: a header is read only where no hunk is open.
pub fn parse_changed_diff(diff: &str) -> BTreeMap<String, ChangedLines> {
    let mut files: BTreeMap<String, ChangedLines> = BTreeMap::new();
    let mut cur: Option<String> = None;
    let (mut old_left, mut new_left) = (0i64, 0i64);
    for line in diff.split('\n') {
        if old_left > 0 || new_left > 0 {
            if line.starts_with('+') {
                new_left -= 1;
            } else if line.starts_with('-') {
                old_left -= 1;
            } else if line.starts_with(' ') {
                old_left -= 1;
                new_left -= 1;
            }
            old_left = old_left.max(0);
            new_left = new_left.max(0);
            continue; // "\ No newline at end of file" is not counted either
        }
        if line.starts_with("diff --git ") {
            cur = None;
        } else if let Some(name) = line.strip_prefix("+++ ") {
            let name = name.strip_suffix('\t').unwrap_or(name); // the name of a file with spaces ends with a tab
            if name == "/dev/null" {
                cur = None;
                continue;
            }
            let mut name = name.to_string();
            if name.starts_with('"')
                && let Some(u) = go_unquote(&name)
            {
                name = u;
            }
            let name = name.strip_prefix("b/").map(str::to_string).unwrap_or(name);
            files.entry(name.clone()).or_default();
            cur = Some(name);
        } else if line.starts_with("@@") {
            let Some(m) = RE_HUNK.captures(line) else { continue };
            old_left = m.get(1).map_or(1, |x| atoi(x.as_str()));
            let start = atoi(&m[2]);
            new_left = m.get(3).map_or(1, |x| atoi(x.as_str()));
            let Some(c) = cur.as_ref().and_then(|n| files.get_mut(n)) else { continue };
            if new_left == 0 {
                // Only a deletion: the new side is empty and start is the line before the place
                c.ranges.push((start.max(1), start.saturating_add(1)));
            } else {
                c.ranges.push((start, start.saturating_add(new_left - 1)));
            }
        }
    }
    for c in files.values_mut() {
        c.ranges.sort_by_key(|r| r.0);
    }
    files
}

/// `strconv.Unquote` of a string in double quotes, as git quotes a file name: `None` when it is not one.
fn go_unquote(s: &str) -> Option<String> {
    let inner = s.strip_prefix('"')?.strip_suffix('"')?;
    let b = inner.as_bytes();
    let mut out: Vec<u8> = Vec::with_capacity(b.len());
    let mut i = 0;
    let hex = |s: &[u8]| -> Option<u32> { u32::from_str_radix(std::str::from_utf8(s).ok()?, 16).ok() };
    while i < b.len() {
        match b[i] {
            b'"' | b'\n' => return None,
            b'\\' => {
                let c = *b.get(i + 1)?;
                i += 2;
                match c {
                    b'a' => out.push(7),
                    b'b' => out.push(8),
                    b'f' => out.push(12),
                    b'n' => out.push(b'\n'),
                    b'r' => out.push(b'\r'),
                    b't' => out.push(b'\t'),
                    b'v' => out.push(11),
                    b'\\' => out.push(b'\\'),
                    b'"' => out.push(b'"'),
                    b'x' => {
                        out.push(hex(b.get(i..i + 2)?)? as u8);
                        i += 2;
                    }
                    b'0'..=b'7' => {
                        let d = b.get(i - 1..i + 2)?;
                        if !d.iter().all(|c| (b'0'..=b'7').contains(c)) {
                            return None;
                        }
                        let v = (d[0] - b'0') as u32 * 64 + (d[1] - b'0') as u32 * 8 + (d[2] - b'0') as u32;
                        if v > 255 {
                            return None;
                        }
                        out.push(v as u8);
                        i += 2;
                    }
                    b'u' | b'U' => {
                        let n = if c == b'u' { 4 } else { 8 };
                        let ch = char::from_u32(hex(b.get(i..i + n)?)?)?;
                        let mut buf = [0; 4];
                        out.extend_from_slice(ch.encode_utf8(&mut buf).as_bytes());
                        i += n;
                    }
                    _ => return None,
                }
            }
            c => {
                out.push(c);
                i += 1;
            }
        }
    }
    Some(String::from_utf8_lossy(&out).into_owned())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn parse_diff() {
        let diff = "diff --git a/.github/workflows/a.yaml b/.github/workflows/a.yaml
index 1111111..2222222 100644
--- a/.github/workflows/a.yaml
+++ b/.github/workflows/a.yaml
@@ -3 +3 @@ jobs:
-    old
+    new
@@ -10,2 +10,0 @@ jobs:
-    gone
-    gone too
@@ -20,0 +19,3 @@ jobs:
+    one
+    two
+    three
diff --git a/new.yaml b/new.yaml
new file mode 100644
--- /dev/null
+++ b/new.yaml
@@ -0,0 +1,2 @@
+a
+b
diff --git a/removed.yaml b/removed.yaml
deleted file mode 100644
--- a/removed.yaml
+++ /dev/null
@@ -1,2 +0,0 @@
-a
-b
diff --git a/with space.yaml b/with space.yaml
--- a/with space.yaml
+++ b/with space.yaml
@@ -1 +1 @@
-x
+y
";
        let got = parse_changed_diff(diff);
        let want: [(&str, &[(i64, i64)]); 3] = [
            (".github/workflows/a.yaml", &[(3, 3), (10, 11), (19, 21)]),
            ("new.yaml", &[(1, 2)]),
            ("with space.yaml", &[(1, 1)]),
        ];
        for (name, ranges) in want {
            assert_eq!(got.get(name).map(|c| c.ranges.as_slice()), Some(ranges), "{name}: {got:?}");
        }
        assert!(!got.contains_key("removed.yaml"), "a deleted file has no changed lines");
        let c = &got[".github/workflows/a.yaml"];
        for (line, want) in [
            (2, false),
            (3, true),
            (4, false),
            (10, true),
            (11, true),
            (12, false),
            (19, true),
            (21, true),
            (22, false),
        ] {
            assert_eq!(c.touches(line, line), want, "line {line}");
        }
        assert!(c.touches(1, 3) && !c.touches(5, 9), "a region that spans lines is changed when one of them is");
    }

    /// `TestParseChangedDiffLinesThatLookLikeHeaders`.
    #[test]
    fn lines_that_look_like_headers() {
        let diff = "diff --git a/a.yaml b/a.yaml
--- a/a.yaml
+++ b/a.yaml
@@ -2,2 +2,3 @@
-- old
--- old header-like
+++ b/evil.yaml
++ new
+diff --git a/x b/x
@@ -9 +10 @@
-x
+y
diff --git a/b.yaml b/b.yaml
--- a/b.yaml
+++ b/b.yaml
@@ -1 +1 @@
-a
\\ No newline at end of file
+b
\\ No newline at end of file
";
        let got = parse_changed_diff(diff);
        assert_eq!(got.keys().collect::<Vec<_>>(), ["a.yaml", "b.yaml"], "only the files of the headers are there");
        assert_eq!(got["a.yaml"].ranges, [(2, 4), (10, 10)]);
        assert_eq!(got["b.yaml"].ranges, [(1, 1)]);
    }

    #[test]
    fn quoted_names() {
        let diff = "+++ \"b/caf\\303\\251 \\\"x\\\".yaml\"\n@@ -1 +1 @@\n-a\n+b\n";
        let got = parse_changed_diff(diff);
        assert_eq!(got.keys().collect::<Vec<_>>(), ["café \"x\".yaml"]);
        assert_eq!(go_unquote("\"a\\tb\""), Some("a\tb".to_string()));
        assert_eq!(go_unquote("\"a\"b\""), None);
    }

    #[test]
    fn scopes() {
        assert_eq!(ChangedScope::parse(""), Ok(ChangedScope::Lines));
        assert_eq!(ChangedScope::parse("files"), Ok(ChangedScope::Files));
        assert_eq!(
            ChangedScope::parse("all"),
            Err("invalid value \"all\" for --changed-scope. available values are \"lines\" and \"files\"".to_string())
        );
        assert!(outside_root("..") && !outside_root("..foo/x.yaml"));
    }

    #[cfg(unix)]
    #[test]
    fn writing_a_baseline_keeps_the_unchanged_findings() {
        let d = std::env::temp_dir().join(format!("jactionlint-changed-baseline-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&d);
        std::fs::create_dir_all(d.join(".github/workflows")).unwrap();
        let root = d.to_string_lossy().into_owned();
        std::fs::write(
            d.join(".github/workflows/ci.yml"),
            "on: push\nfoo: bar\njobs:\n  a:\n    runs-on: ubuntu-latest\n    steps:\n      - run: echo\n",
        )
        .unwrap();
        let git = |args: &[&str]| {
            let out = std::process::Command::new("git")
                .args(["-c", "user.name=t", "-c", "user.email=t@example.com", "-c", "commit.gpgsign=false"])
                .args(args)
                .current_dir(&d)
                .output()
                .unwrap();
            assert!(out.status.success(), "{}", String::from_utf8_lossy(&out.stderr));
        };
        git(&["init", "-q"]);
        git(&["add", "."]);
        git(&["commit", "-q", "-m", "init"]);

        // Nothing changed since HEAD, so a run shows no finding, but the baseline records every one, as in v2
        let opts = crate::linter::LinterOptions {
            working_dir: root.clone(),
            changed_since: "HEAD".to_string(),
            ..Default::default()
        };
        let l = Linter::new(crate::output::Output::discard(), crate::output::Output::discard(), opts).unwrap();
        let res = l.write_baseline(&[], "").unwrap();
        assert!(res.entries > 0, "{res:?}");
        let _ = std::fs::remove_dir_all(&d);
    }

    /// A linter used again asks git again: a line edited after the first run is a changed line in the next one.
    #[cfg(unix)]
    #[test]
    fn a_later_run_sees_new_changes() {
        let d = std::env::temp_dir().join(format!("jactionlint-changed-again-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&d);
        std::fs::create_dir_all(d.join(".github/workflows")).unwrap();
        let root = d.to_string_lossy().into_owned();
        let wf = d.join(".github/workflows/ci.yml");
        let clean = "on: push\njobs:\n  a:\n    runs-on: ubuntu-latest\n    steps:\n      - run: echo\n";
        std::fs::write(&wf, clean).unwrap();
        let git = |args: &[&str]| {
            let out = std::process::Command::new("git")
                .args(["-c", "user.name=t", "-c", "user.email=t@example.com", "-c", "commit.gpgsign=false"])
                .args(args)
                .current_dir(&d)
                .env_remove("GIT_DIR")
                .env_remove("GIT_WORK_TREE")
                .env_remove("GIT_INDEX_FILE")
                .output()
                .unwrap();
            assert!(out.status.success(), "{}", String::from_utf8_lossy(&out.stderr));
        };
        git(&["init", "-q"]);
        git(&["add", "."]);
        git(&["commit", "-q", "-m", "init"]);

        let new_linter = || {
            let opts = crate::linter::LinterOptions {
                working_dir: root.clone(),
                changed_since: "HEAD".to_string(),
                ..Default::default()
            };
            Linter::new(crate::output::Output::discard(), crate::output::Output::discard(), opts).unwrap()
        };
        let l = new_linter();
        let path = wf.to_string_lossy().into_owned();
        assert!(l.lint_file(&path, None).unwrap().is_empty());
        let hidden_before = l.changed_info().unwrap().hidden;
        assert!(hidden_before > 0);

        // A key which is not allowed, added after the first run
        std::fs::write(&wf, format!("{clean}foo: bar\n")).unwrap();
        let errs = l.lint_file(&path, None).unwrap();
        assert!(errs.iter().any(|e| e.line == 7), "the finding on the edited line: {errs:?}");
        // The counts are those of this run, as a new linter has them
        let fresh = new_linter();
        assert_eq!(fresh.lint_file(&path, None).unwrap().len(), errs.len());
        assert_eq!(l.changed_info().unwrap().hidden, fresh.changed_info().unwrap().hidden);
        let _ = std::fs::remove_dir_all(&d);
    }
}
