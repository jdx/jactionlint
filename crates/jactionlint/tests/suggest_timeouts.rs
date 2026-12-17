//! The Go tests of `--suggest-timeouts` (timeout_history_test.go). The runs come from fixtures instead of the fake
//! HTTP server of v2; the request counts of the client are left to the tests of the HTTP client. The usage errors are
//! checked through the command, which fails before any lookup.

mod common;

use std::sync::{Arc, Mutex, MutexGuard};

use common::temp_dir;
use jactionlint::cli::Command;
use jactionlint::linter::timeouts::{TimeoutOptions, TimeoutUnmatched};
use jactionlint::{Linter, LinterOptions, Output};
use jactionlint_github::client::{
    CompareStatus, GitHubAdvisory, GitHubBranchList, GitHubRepo, GitHubRunJobs, GitHubTagList, GitHubWorkflowRun,
    RefNamespace,
};
use jactionlint_github::{Capability, Ctx, FixtureGitHubClient, GhError, GhResult, GitHubClient};

const WORKFLOW: &str = "on: push
jobs:
  build:
    runs-on: ubuntu-latest
    steps:
      - run: make
  test:
    runs-on: ubuntu-latest
    timeout-minutes: 20
    strategy:
      matrix:
        os: [a, b]
    steps:
      - run: make test
  lint:
    name: Lint ${{ matrix.x }}
    runs-on: ubuntu-latest
    strategy:
      matrix:
        x: [one]
    steps:
      - run: make lint
  rare:
    runs-on: ubuntu-latest
    steps:
      - run: make rare
  never:
    runs-on: ubuntu-latest
    steps:
      - run: make never
  deploy:
    uses: ./.github/workflows/deploy.yaml
";

/// GITHUB_REPOSITORY names the repository of the report: the tests of this file set it, one at a time.
static ENV: Mutex<()> = Mutex::new(());

fn repository(v: &str) -> MutexGuard<'static, ()> {
    let g = ENV.lock().unwrap_or_else(|e| e.into_inner());
    // SAFETY: the tests of this binary which read or write the environment hold the lock
    unsafe { std::env::set_var("GITHUB_REPOSITORY", v) };
    g
}

/// `runJobsJSON`: the jobs of a run: name, conclusion and the duration in seconds.
fn run_jobs(jobs: &[(&str, &str, i64)]) -> String {
    let parts: Vec<String> = jobs
        .iter()
        .map(|(name, conclusion, d)| {
            format!(
                r#"{{"name":"{name}","conclusion":"{conclusion}","started_at":"2026-10-01T10:00:00Z","completed_at":"2026-10-01T{:02}:{:02}:{:02}Z"}}"#,
                10 + d / 3600,
                d / 60 % 60,
                d % 60
            )
        })
        .collect();
    format!(r#"{{"jobs":[{}]}}"#, parts.join(","))
}

/// A job of a run: name, conclusion and the duration in seconds.
type Job = (&'static str, &'static str, i64);

/// `timeoutHistoryAPI` as fixtures.
fn history() -> String {
    let runs: [(i64, Vec<Job>); 4] = [
        (
            1,
            vec![
                ("build", "success", 60),
                ("test (a)", "success", 600),
                ("test (b)", "success", 300),
                ("Lint one", "success", 30),
                ("rare", "success", 100),
                ("deploy / publish", "success", 50),
                ("Custom name", "success", 10),
            ],
        ),
        (
            2,
            vec![
                ("build", "success", 120),
                ("test (a)", "success", 660),
                ("test (b)", "success", 320),
                ("Lint one", "success", 40),
                ("rare", "success", 130),
                ("build", "failure", 9999),
                ("test (a)", "skipped", 0),
            ],
        ),
        (
            3,
            vec![
                ("build", "success", 90),
                ("test (a)", "success", 630),
                ("test (b)", "success", 310),
                ("Lint one", "success", 35),
                ("Custom name", "success", 10),
            ],
        ),
        (4, vec![("build", "success", 200), ("test (a)", "success", 900), ("test (b)", "success", 330)]),
    ];
    let jobs: Vec<String> = runs.iter().map(|(id, j)| format!(r#""{id}":{}"#, run_jobs(j))).collect();
    format!(
        r#"{{"repos":{{"o/r":{{"workflow_runs":{{"ci.yaml":{{"runs":[
            {{"id":4,"created_at":"2026-10-04T08:00:00Z","event":"push"}},
            {{"id":3,"created_at":"2026-10-03T08:00:00Z","event":"push"}},
            {{"id":2,"created_at":"2026-10-02T08:00:00Z","event":"pull_request"}},
            {{"id":1,"created_at":"2026-09-30T23:30:00Z","event":"push"}}],
            "jobs":{{{}}}}}}}}}}}}}"#,
        jobs.join(",")
    )
}

/// `onlineProject`: a repository with the workflow .github/workflows/ci.yaml.
fn project(name: &str, workflow: &str) -> String {
    let d = temp_dir(name);
    std::fs::create_dir_all(d.join(".github/workflows")).unwrap();
    std::fs::create_dir_all(d.join(".git")).unwrap();
    std::fs::write(d.join(".github/workflows/ci.yaml"), workflow).unwrap();
    d.to_string_lossy().to_string()
}

fn linter(root: &str, client: Arc<dyn GitHubClient>) -> Linter {
    let opts = LinterOptions {
        working_dir: root.to_string(),
        online: true,
        github_client: Some(client),
        ..Default::default()
    };
    Linter::new(Output::discard(), Output::discard(), opts).unwrap()
}

fn fixture(json: &str) -> Arc<dyn GitHubClient> {
    Arc::new(FixtureGitHubClient::new(json.as_bytes()).unwrap())
}

/// The jobs of the run 2 cannot be read: a 403.
struct Forbidden(Arc<dyn GitHubClient>);

impl GitHubClient for Forbidden {
    fn supports(&self, c: Capability) -> bool {
        self.0.supports(c)
    }
    fn repository(&self, ctx: &Ctx, o: &str, r: &str) -> GhResult<GitHubRepo> {
        self.0.repository(ctx, o, r)
    }
    fn tags(&self, ctx: &Ctx, o: &str, r: &str) -> GhResult<GitHubTagList> {
        self.0.tags(ctx, o, r)
    }
    fn resolve_ref(&self, ctx: &Ctx, o: &str, r: &str, ns: RefNamespace, name: &str) -> GhResult<(String, bool)> {
        self.0.resolve_ref(ctx, o, r, ns, name)
    }
    fn branches(&self, ctx: &Ctx, o: &str, r: &str, limit: usize) -> GhResult<GitHubBranchList> {
        self.0.branches(ctx, o, r, limit)
    }
    fn compare(&self, ctx: &Ctx, o: &str, r: &str, base: &str, head: &str) -> GhResult<CompareStatus> {
        self.0.compare(ctx, o, r, base, head)
    }
    fn advisories(&self, ctx: &Ctx, o: &str, r: &str) -> GhResult<Vec<GitHubAdvisory>> {
        self.0.advisories(ctx, o, r)
    }
    fn workflow_runs(&self, ctx: &Ctx, o: &str, r: &str, f: &str, limit: usize) -> GhResult<Vec<GitHubWorkflowRun>> {
        self.0.workflow_runs(ctx, o, r, f, limit)
    }
    fn run_jobs(&self, ctx: &Ctx, o: &str, r: &str, id: i64) -> GhResult<GitHubRunJobs> {
        if id == 2 {
            return Err(GhError::status(403, "Resource not accessible by integration"));
        }
        self.0.run_jobs(ctx, o, r, id)
    }
}

#[test]
fn suggest_timeouts() {
    let _g = repository("o/r");
    let root = project("timeouts", WORKFLOW);
    let l = linter(&root, fixture(&history()));
    let rep = l.suggest_timeouts(&[], None, TimeoutOptions { runs: 5, buffer: 0.0 }).unwrap();
    assert_eq!(
        (rep.version, rep.repository.as_str(), rep.runs, rep.buffer, rep.complete, rep.workflows.len()),
        (1, "o/r", 5, 2.0, true, 1),
        "{rep:?}"
    );
    let wf = &rep.workflows[0];
    assert_eq!(
        (wf.path.as_str(), wf.runs, wf.oldest.as_str(), wf.newest.as_str()),
        (".github/workflows/ci.yaml", 4, "2026-09-30", "2026-10-04")
    );
    type Row = (&'static str, Option<f64>, usize, usize, Option<f64>, Option<f64>, Option<f64>, i64, String);
    let got: Vec<(String, Row)> = wf
        .jobs
        .iter()
        .map(|j| {
            let row = (
                j.kind,
                j.declared_minutes,
                j.legs,
                j.samples,
                j.min_minutes,
                j.median_minutes,
                j.max_minutes,
                j.suggested_minutes,
                j.note.clone(),
            );
            (j.id.clone(), row)
        })
        .collect();
    let s = String::new;
    let want: Vec<(String, Row)> = vec![
        // 60, 90, 120 and 200 seconds: the failed run of the job is not a sample
        ("build".into(), ("job", None, 1, 4, Some(1.0), Some(1.8), Some(3.3), 7, s())),
        // two legs, 4 runs each (8 samples; the skipped execution is not one), the longest is 15 minutes
        ("test".into(), ("matrix", Some(20.0), 2, 8, Some(5.0), Some(7.8), Some(15.0), 30, s())),
        // the name has an expression
        ("lint".into(), ("matrix", None, 1, 3, Some(0.5), Some(0.6), Some(0.7), 2, s())),
        // two samples: too few
        (
            "rare".into(),
            ("job", None, 1, 2, Some(1.7), Some(1.9), Some(2.2), 0, "only 2 sample(s): too few for a suggestion".into()),
        ),
        ("never".into(), ("job", None, 0, 0, None, None, None, 0, "no successful execution of this job on record".into())),
        (
            "deploy".into(),
            (
                "reusable-workflow",
                None,
                0,
                0,
                None,
                None,
                None,
                0,
                "a call of a reusable workflow: the timeouts belong to the jobs of the called workflow, which this report does not follow".into(),
            ),
        ),
    ];
    assert_eq!(got, want);
    assert_eq!(wf.unmatched, vec![TimeoutUnmatched { name: "Custom name".into(), samples: 2 }]);
    assert_eq!(rep.largest_suggested_minutes, 30);

    // A different buffer: 200 seconds = 3.33 minutes, times 1.5
    let rep = l.suggest_timeouts(&[], None, TimeoutOptions { runs: 5, buffer: 1.5 }).unwrap();
    assert!(rep.json().contains("\"suggested_minutes\": 5"), "{}", rep.json());

    let text = rep.text();
    let rep2 = linter(&root, fixture(&history()))
        .suggest_timeouts(&[], None, TimeoutOptions { runs: 5, buffer: 0.0 })
        .unwrap()
        .text();
    for want in [
        ".github/workflows/ci.yaml (4 runs, 2026-09-30 to 2026-10-04)",
        "build",
        "timeout-minutes not set",
        "samples 4",
        "max 3.3",
        "suggested 7",
        "test (matrix, 2 legs)",
        "timeout-minutes: 20",
        "suggested 30",
        "only 2 sample(s): too few for a suggestion",
        "deploy (calls a workflow)",
        "not matched to a job of the file: \"Custom name\" (2 samples",
        "The largest suggestion is 30 minutes",
        "a single default-minutes of the rule missing-timeout",
        "it is what happened in the runs on record, not a bound on the next one",
        "jactionlint writes none of these numbers",
    ] {
        assert!(rep2.contains(want), "the report does not contain {want:?}:\n{rep2}");
    }
    assert!(text.contains("suggested 5"));
    // The workflow is not touched
    assert_eq!(std::fs::read_to_string(format!("{root}/.github/workflows/ci.yaml")).unwrap(), WORKFLOW);
}

#[test]
fn suggest_timeouts_failures() {
    let _g = repository("o/r");
    let root = project("timeouts-failures", WORKFLOW);
    // GitHub does not know the workflow
    let rep = linter(&root, fixture(r#"{"repos":{"o/r":{}}}"#))
        .suggest_timeouts(&[], None, TimeoutOptions::default())
        .unwrap()
        .text();
    assert!(rep.contains("GitHub has no runs for this file") && !rep.contains("suggested"), "{rep}");

    for (args, want) in [
        (&["--suggest-timeouts", "--no-online"][..], "cannot be combined with --no-online"),
        (&["--suggest-timeouts", "--timeout-history-runs", "0"], "between 1 and 100"),
        (&["--suggest-timeouts", "--timeout-history-runs", "101"], "between 1 and 100"),
        (&["--suggest-timeouts", "--timeout-buffer", "0.5"], "at least 1"),
        (&["--timeout-buffer", "3"], "only with --suggest-timeouts"),
        (&["--suggest-timeouts", "--format", "sarif"], "text and json only"),
        (&["--suggest-timeouts", "--fix"], "only reads"),
        (&["--suggest-timeouts", "-"], "stdin"),
        (&["--suggest-timeouts", "--export-facts"], "cannot be combined"),
        (&["--suggest-timeouts", "--changed-since", "main"], "cannot be combined"),
    ] {
        let (code, err) = command(&root, args);
        assert!(code == 2 && err.contains(want), "{args:?}: status {code}: {err}");
    }
    drop(_g);
    let _g = repository("");
    let err = linter(&root, fixture(&history())).suggest_timeouts(&[], None, TimeoutOptions::default()).unwrap_err();
    assert!(err.message.contains("could not tell the GitHub repository"), "{}", err.message);
}

/// The command in the directory, with GitHub out of reach: only the checks of the options run.
fn command(root: &str, args: &[&str]) -> (i32, String) {
    let (out, _) = Output::buffer();
    let (err, eb) = Output::buffer();
    let mut stdin = std::io::empty();
    let mut cmd =
        Command { stdin: &mut stdin, stdout: out, stderr: err, working_dir: root.to_string(), on_rules_created: None };
    let mut a = vec!["jactionlint".to_string()];
    a.extend(args.iter().map(|s| s.to_string()));
    let code = cmd.main(&a);
    (code, eb.text())
}

/// A name that is only an expression fits every name of a run, so it must fit none.
#[test]
fn suggest_timeouts_name_that_is_only_an_expression() {
    let _g = repository("o/r");
    let fixtures = r#"{"repos":{"o/r":{"workflow_runs":{"ci.yaml":{
		"runs":[{"id":1,"created_at":"2026-10-01T00:00:00Z"},{"id":2,"created_at":"2026-10-02T00:00:00Z"},{"id":3,"created_at":"2026-10-03T00:00:00Z"}],
		"jobs":{
			"1":{"jobs":[{"name":"build","conclusion":"success","started_at":"2026-10-01T10:00:00Z","completed_at":"2026-10-01T10:01:00Z"},{"name":"ubuntu-latest","conclusion":"success","started_at":"2026-10-01T10:00:00Z","completed_at":"2026-10-01T10:50:00Z"}]},
			"2":{"jobs":[{"name":"build","conclusion":"success","started_at":"2026-10-01T10:00:00Z","completed_at":"2026-10-01T10:02:00Z"},{"name":"ubuntu-latest","conclusion":"success","started_at":"2026-10-01T10:00:00Z","completed_at":"2026-10-01T10:50:00Z"}]},
			"3":{"jobs":[{"name":"build","conclusion":"success","started_at":"2026-10-01T10:00:00Z","completed_at":"2026-10-01T10:03:00Z"},{"name":"ubuntu-latest","conclusion":"success","started_at":"2026-10-01T10:00:00Z","completed_at":"2026-10-01T10:50:00Z"}]}}}}}}}"#;
    let root = project(
        "timeouts-expression",
        "on: push\njobs:\n  build:\n    runs-on: ubuntu-latest\n    steps:\n      - run: make\n  matrix:\n    name: ${{ matrix.os }}\n    runs-on: ${{ matrix.os }}\n    strategy:\n      matrix:\n        os: [ubuntu-latest]\n    steps:\n      - run: make\n",
    );
    let rep =
        linter(&root, fixture(fixtures)).suggest_timeouts(&[], None, TimeoutOptions { runs: 3, buffer: 0.0 }).unwrap();
    let wf = &rep.workflows[0];
    let b = wf.jobs.iter().find(|j| j.id == "build").unwrap();
    assert!(b.samples == 3 && b.max_minutes == Some(3.0) && b.suggested_minutes == 6, "{b:?}");
    let m = wf.jobs.iter().find(|j| j.id == "matrix").unwrap();
    assert!(m.samples == 0 && m.suggested_minutes == 0 && m.note.contains("only an expression"), "{m:?}");
    assert_eq!(wf.unmatched, vec![TimeoutUnmatched { name: "ubuntu-latest".into(), samples: 3 }]);
}

#[test]
fn suggest_timeouts_fixture_client() {
    let _g = repository("o/r");
    let fixtures = r#"{"repos":{"o/r":{"workflow_runs":{"ci.yaml":{
		"runs":[{"id":1,"created_at":"2026-10-01T00:00:00Z"},{"id":2,"created_at":"2026-10-02T00:00:00Z"},{"id":3,"created_at":"2026-10-03T00:00:00Z"}],
		"jobs":{"1":{"jobs":[{"name":"build","conclusion":"success","started_at":"2026-10-01T10:00:00Z","completed_at":"2026-10-01T10:01:00Z"}]},
		        "2":{"jobs":[{"name":"build","conclusion":"success","started_at":"2026-10-01T10:00:00Z","completed_at":"2026-10-01T10:02:00Z"}]},
		        "3":{"jobs":[{"name":"build","conclusion":"success","started_at":"2026-10-01T10:00:00Z","completed_at":"2026-10-01T10:05:00Z"}]}}}}}}}"#;
    let root = project(
        "timeouts-fixture",
        "on: push\njobs:\n  build:\n    runs-on: ubuntu-latest\n    steps:\n      - run: make\n",
    );
    let rep =
        linter(&root, fixture(fixtures)).suggest_timeouts(&[], None, TimeoutOptions { runs: 3, buffer: 0.0 }).unwrap();
    let j = &rep.workflows[0].jobs[0];
    assert!(j.samples == 3 && j.suggested_minutes == 10 && j.max_minutes == Some(5.0) && rep.complete, "{j:?}");
}

/// A run whose jobs cannot be read is counted and said, and the numbers are from the others.
#[test]
fn suggest_timeouts_incomplete() {
    let _g = repository("o/r");
    let root = project("timeouts-incomplete", WORKFLOW);
    let l = linter(&root, Arc::new(Forbidden(fixture(&history()))));
    let rep = l.suggest_timeouts(&[], None, TimeoutOptions { runs: 5, buffer: 0.0 }).unwrap();
    assert!(!rep.complete && rep.skipped_lookups > 0, "a failed lookup must make the report incomplete: {rep:?}");
    let b = rep.workflows[0].jobs.iter().find(|j| j.id == "build").unwrap();
    assert_eq!(b.samples, 3); // the run 2 (120 seconds) is missing
    assert!(rep.text().contains("Incomplete: "));

    // --online=strict fails the run
    let opts = LinterOptions {
        working_dir: root.clone(),
        online: true,
        online_options: jactionlint_config::online::OnlineOptions {
            mode: jactionlint_config::online::OnlineMode::Strict,
            mode_raw: "strict".to_string(),
            mode_set: true,
            ..Default::default()
        },
        github_client: Some(Arc::new(Forbidden(fixture(&history())))),
        ..Default::default()
    };
    let l = Linter::new(Output::discard(), Output::discard(), opts).unwrap();
    l.suggest_timeouts(&[], None, TimeoutOptions { runs: 5, buffer: 0.0 }).unwrap();
    assert!(l.online_failed(), "skipped {} {:?}", l.online_skipped(), l.online_coverage());
}
