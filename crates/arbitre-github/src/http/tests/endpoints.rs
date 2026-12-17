//! The client parts of online_bulk_advisories_test.go, online_environment_test.go, online_immutable_test.go,
//! online_repojacking_test.go and timeout_history_test.go: the endpoints of the optional interfaces.

use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::{Arc, Mutex};
use std::time::Duration;

use super::super::client::{HttpGitHubOptions, MAX_BULK_ADVISORY_PAGES};
use super::fake::{FakeGitHub, Resp};
use crate::client::{Ctx, GitHubClient};
use crate::error::Sentinel;

const HOUR: Duration = Duration::from_secs(3600);
const SECRET_TOKEN: &str = "ghp_SuperSecretTokenValue0123456789";

fn o() -> HttpGitHubOptions {
    HttpGitHubOptions::default()
}

fn invalid(r: crate::error::GhResult<impl std::fmt::Debug>) -> bool {
    matches!(r, Err(e) if e.is(Sentinel::InvalidGitHubName))
}

#[test]
fn action_advisories() {
    let f = FakeGitHub::new();
    let requests = Arc::new(AtomicUsize::new(0));
    let bad = Arc::new(Mutex::new(Vec::new()));
    let (r2, b2) = (requests.clone(), bad.clone());
    f.handle("/advisories", move |r| {
        r2.fetch_add(1, Ordering::SeqCst);
        if r.query("ecosystem") != "actions" || r.query("per_page") != "100" || !r.query("affects").is_empty() {
            b2.lock().unwrap().push(format!("{:?}", r.query));
        }
        Resp::ok(
            r#"[
		 {"ghsa_id":"GHSA-1","summary":"s","severity":"high","html_url":"u","vulnerabilities":[
		   {"package":{"ecosystem":"actions","name":"o/r"},"vulnerable_version_range":"< 2","first_patched_version":"2"},
		   {"package":{"ecosystem":"npm","name":"o/r"},"vulnerable_version_range":"< 9"}]},
		 {"ghsa_id":"GHSA-2","withdrawn_at":"2024-01-01T00:00:00Z","vulnerabilities":[]},
		 {"ghsa_id":"GHSA-1","vulnerabilities":[]},
		 {"ghsa_id":"GHSA-3","vulnerabilities":[{"package":{"ecosystem":"actions","name":"o/r/sub"},"vulnerable_version_range":"<= 1"}]}]"#,
        )
    });
    let dir = f.tempdir();
    let ctx = Ctx::new();
    let c = f.client(HttpGitHubOptions { cache_dir: dir.clone(), ttl: HOUR, ..o() });
    let advs = c.action_advisories(&ctx).unwrap();
    assert!(advs.len() == 2 && advs[0].id == "GHSA-1" && advs[1].id == "GHSA-3", "{advs:?}");
    assert!(advs[0].vulnerabilities.len() == 1 && advs[0].vulnerabilities[0].first_patched == "2", "{:?}", advs[0]);
    // The cache of the disk serves the next client
    f.client(HttpGitHubOptions { cache_dir: dir, ttl: HOUR, ..o() }).action_advisories(&ctx).unwrap();
    assert_eq!(requests.load(Ordering::SeqCst), 1, "the second client should use the cache");
    assert!(bad.lock().unwrap().is_empty(), "unexpected queries {:?}", bad.lock().unwrap());
}

#[test]
fn action_advisories_truncated() {
    let f = FakeGitHub::new();
    let pages = Arc::new(AtomicUsize::new(0));
    let (p2, url) = (pages.clone(), f.url.clone());
    f.handle("/advisories", move |_| {
        let n = p2.fetch_add(1, Ordering::SeqCst) + 1;
        Resp::ok(format!(r#"[{{"ghsa_id":"GHSA-{n}","vulnerabilities":[]}}]"#))
            .header("Link", format!(r#"<{url}/advisories?ecosystem=actions&per_page=100&page={}>; rel="next""#, n + 1))
    });
    let e = f.client(o()).action_advisories(&Ctx::new()).unwrap_err();
    assert!(e.is(Sentinel::ListTruncated), "a list of more pages than are read is an error: {e}");
    assert_eq!(pages.load(Ordering::SeqCst), MAX_BULK_ADVISORY_PAGES);
}

#[test]
fn action_advisories_never_print_the_token() {
    let f = FakeGitHub::new();
    f.handle("/advisories", |r| {
        let tok = r.header("Authorization").trim_start_matches("Bearer ").to_string();
        Resp::with(500, format!(r#"{{"message":"bad request {tok}"}}"#))
    });
    let out: Arc<Mutex<String>> = Arc::default();
    let o2 = out.clone();
    let say: crate::session::Notify = Arc::new(move |m: &str| o2.lock().unwrap().push_str(&format!("{m}\n")));
    let c =
        f.client(HttpGitHubOptions { token: SECRET_TOKEN.into(), debug: Some(say.clone()), retries: Some(0), ..o() });
    let e = c.action_advisories(&Ctx::new()).unwrap_err();
    say(&format!("error: {e}"));
    let out = out.lock().unwrap();
    assert!(!out.contains(SECRET_TOKEN), "the token was printed:\n{out}");
}

fn environment_json(rules: &str) -> String {
    format!(r#"{{"id":1,"name":"x","protection_rules":[{rules}],"deployment_branch_policy":null}}"#)
}

#[test]
fn environment() {
    let f = FakeGitHub::new();
    f.json("/repos/o/r/environments/RTD deploys", &environment_json(r#"{"id":3,"type":"branch_policy"}"#));
    f.json(
        "/repos/o/r/environments/PyPI",
        &environment_json(r#"{"id":3,"type":"branch_policy"},{"id":4,"type":"required_reviewers","reviewers":[]}"#),
    );
    let c = f.client(o());
    let ctx = Ctx::new();
    assert!(!c.environment(&ctx, "o", "r", "RTD deploys").unwrap().required_reviewers);
    assert!(c.environment(&ctx, "o", "r", "PyPI").unwrap().required_reviewers);
    assert!(c.environment(&ctx, "o", "r", "other").unwrap_err().is(Sentinel::NotFound));
    // A name which changes the path is not sent
    let n = f.total();
    for name in ["a/b", "..", ".", "", "a%2Fb", "a\nb", "${{ matrix.env }}"] {
        assert!(invalid(c.environment(&ctx, "o", "r", name)), "{name:?}");
    }
    assert_eq!(f.total(), n, "requests for invalid names");
}

#[test]
fn release() {
    let f = FakeGitHub::new();
    f.json("/repos/o/r/releases/tags/v1.2.3", r#"{"id":1,"tag_name":"v1.2.3","immutable":true,"draft":false}"#);
    f.json("/repos/o/r/releases/tags/v1.2.2", r#"{"tag_name":"v1.2.2"}"#); // a Server which has no such field
    let c = f.client(o());
    let ctx = Ctx::new();
    let r = c.release(&ctx, "o", "r", "v1.2.3").unwrap();
    assert!(r.immutable && r.tag == "v1.2.3", "{r:?}");
    assert!(!c.release(&ctx, "o", "r", "v1.2.2").unwrap().immutable);
    assert!(c.release(&ctx, "o", "r", "v9").unwrap_err().is(Sentinel::NotFound));
    let n = f.total();
    for tag in ["", "a/b", "..", "a b", "a%2Fb", "x\n"] {
        assert!(invalid(c.release(&ctx, "o", "r", tag)), "{tag:?}");
    }
    assert_eq!(f.total(), n, "requests for invalid tags");
}

#[test]
fn owner() {
    let f = FakeGitHub::new();
    f.json("/users/octo-org", r#"{"login":"Octo-Org","type":"Organization"}"#);
    // The fake is the host whose answers about owners count, as api.github.com is
    let host = f.url.trim_start_matches("http://").to_string();
    let c = f.client(HttpGitHubOptions { owner_lookup_host: host, ..o() });
    let ctx = Ctx::new();
    let ow = c.owner(&ctx, "octo-org").unwrap();
    assert!(ow.login == "Octo-Org" && ow.kind == "Organization", "{ow:?}");
    assert!(c.owner(&ctx, "nobody").unwrap_err().is(Sentinel::NotFound));
    let n = f.total();
    for name in ["", "a/b", "..", "-x", "a b", "x-", "a%2Fb"] {
        assert!(invalid(c.owner(&ctx, name)), "{name:?}");
    }
    assert_eq!(f.total(), n, "requests for invalid names");
    // Another host says nothing about the owners of github.com
    let other = f.client(o());
    assert!(other.owner(&ctx, "octo-org").unwrap_err().is(Sentinel::NoOwnerLookup));
}

/// The client follows the redirect of a renamed repository and says what its name is now.
#[test]
fn repository_full_name() {
    let f = FakeGitHub::new();
    f.handle("/repos/old/act", |_| Resp::redirect("/repositories/42", 301));
    f.json(
        "/repositories/42",
        r#"{"id":42,"full_name":"new/act","private":false,"archived":false,"default_branch":"main"}"#,
    );
    let c = f.client(HttpGitHubOptions { token: "tok".into(), ..o() });
    let r = c.repository(&Ctx::new(), "old", "act").unwrap();
    assert_eq!(r.full_name, "new/act");
    for a in f.auth() {
        assert_eq!(a, "Bearer tok", "the token must go with the redirect to the same host");
    }
}

/// `timeoutHistoryAPI`: the runs of a workflow and the jobs of a run.
#[test]
fn workflow_runs_and_jobs() {
    let f = FakeGitHub::new();
    let bad = Arc::new(Mutex::new(Vec::new()));
    let b2 = bad.clone();
    f.handle("/repos/o/r/actions/workflows/ci.yaml/runs", move |r| {
        if r.query("status") != "success" || r.query("per_page") != "5" {
            b2.lock().unwrap().push(format!("{:?}", r.query));
        }
        Resp::ok(
            r#"{"total_count":4,"workflow_runs":[
			{"id":4,"created_at":"2026-10-04T08:00:00Z","event":"push"},
			{"id":3,"created_at":"2026-10-03T08:00:00Z","event":"push"},
			{"id":2,"created_at":"2026-10-02T08:00:00Z","event":"pull_request"},
			{"id":1,"created_at":"2026-09-30T23:30:00Z","event":"push"}]}"#,
        )
        .header("Content-Type", "application/json")
    });
    let job = |name: &str, conclusion: &str, end: &str| {
        format!(
            r#"{{"name":"{name}","conclusion":"{conclusion}","started_at":"2026-10-01T10:00:00Z","completed_at":"{end}"}}"#
        )
    };
    let jobs = format!(
        r#"{{"total_count":3,"jobs":[{},{}]}}"#,
        job("build", "success", "2026-10-01T10:01:00Z"),
        job("test (a)", "failure", "2026-10-01T10:10:00Z")
    );
    let bad_filter = bad.clone();
    f.handle("/repos/o/r/actions/runs/1/jobs", move |r| {
        if r.query("filter") != "latest" || r.query("per_page") != "100" {
            bad_filter.lock().unwrap().push(format!("{:?}", r.query));
        }
        Resp::ok(jobs.clone())
    });
    let c = f.client(o());
    let ctx = Ctx::new();
    let runs = c.workflow_runs(&ctx, "o", "r", "ci.yaml", 5).unwrap();
    assert_eq!(runs.len(), 4);
    assert!(runs[0].id == 4 && runs[2].event == "pull_request", "{runs:?}");
    assert_eq!(runs[3].created_at, crate::time::parse_rfc3339("2026-09-30T23:30:00Z"));
    let j = c.run_jobs(&ctx, "o", "r", 1).unwrap();
    assert!(j.truncated && j.jobs.len() == 2 && j.jobs[1].conclusion == "failure", "{j:?}");
    assert_eq!(j.jobs[0].completed_at, crate::time::parse_rfc3339("2026-10-01T10:01:00Z"));
    // A workflow which GitHub does not know
    assert!(c.workflow_runs(&ctx, "o", "r", "other.yaml", 5).unwrap_err().is(Sentinel::NotFound));
    let n = f.total();
    assert!(invalid(c.workflow_runs(&ctx, "o", "r", "../x.yaml", 5)));
    assert!(invalid(c.run_jobs(&ctx, "o", "r", 0)));
    assert_eq!(f.total(), n, "requests for invalid names");
    assert!(bad.lock().unwrap().is_empty(), "unexpected queries {:?}", bad.lock().unwrap());
}
