//! Whether the `environment:` of a job holds it back (rule_environment_gate.go), for the rules which trust the
//! reviewers of an environment: untrusted-checkout, untrusted-artifact and agentic-actions.
//!
//! Without the online checks every environment is trusted, as it always was. With them the environment of the
//! repository is looked at (`onlineSession.EnvironmentGate`): one with no required reviewers, or one that does not
//! exist, is only a name, and the rule reports as it does for a job without an environment. When the lookup does not
//! work the environment is trusted.
//!
//! The online checks are step 12 of the port: until then [`EnvironmentGates::new`] returns `None`, which trusts every
//! environment, as v2 does without `JACTIONLINT_ONLINE`.

use jactionlint_core::gofmt::go_quote;
use jactionlint_workflow::ast::Job;

use crate::pass::DebugLog;
use crate::rule::RuleEnv;

/// What is known about the protection of an environment (`environmentGate`).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum EnvironmentGate {
    /// The lookup did not work: the environment is trusted as before (`gateUnknown`).
    Unknown,
    /// The environment has required reviewers (`gateReviewers`).
    Reviewers,
    /// The environment exists and has no required reviewers (`gateNone`).
    None,
    /// The environment does not exist in a public repository (`gateMissing`). A job which names it creates it,
    /// empty, when it runs.
    Missing,
}

/// How the gates look an environment up: the owner, the repository and the name of the environment.
pub type EnvironmentLookup = Box<dyn Fn(&str, &str, &str) -> Result<EnvironmentGate, String> + Send + Sync>;

/// The gates of the file being linted (`environmentGates`). `None` in its place trusts every environment.
pub struct EnvironmentGates {
    lookup: EnvironmentLookup,
    /// "owner/repo" of the repository the workflow is in.
    repo: String,
    debug: Option<DebugLog>,
}

impl EnvironmentGates {
    /// `newEnvironmentGates`: the gates of the file being linted, or `None` when they cannot be asked: the online
    /// checks are off, or the repository of the file is not known. The online checks are not ported yet (step 12),
    /// so it is always `None`.
    pub fn new(_env: &RuleEnv<'_>, _debug: Option<DebugLog>) -> Option<EnvironmentGates> {
        // TODO(step 12): the online session of the RuleEnv and `RuleEnv.repository` (GITHUB_REPOSITORY, or the
        // remote "origin" of the clone)
        None
    }

    /// Gates which ask `lookup` about the environments of the repository "owner/repo".
    pub fn with_lookup(repo: &str, lookup: EnvironmentLookup, debug: Option<DebugLog>) -> EnvironmentGates {
        EnvironmentGates { lookup, repo: repo.to_string(), debug }
    }

    /// `noGate`: whether the environment of the job is no gate: it has no required reviewers, or it does not exist.
    /// The text says so, for the message of the finding. It is `None` for a job without an environment and when it
    /// is not known, so that the caller keeps trusting the environment.
    pub fn no_gate(&self, job: &Job) -> Option<String> {
        let name = &job.environment.as_ref()?.name.as_ref()?.value;
        let (owner, repo) = self.repo.split_once('/').unwrap_or((&self.repo, ""));
        let gate = match (self.lookup)(owner, repo, name) {
            Ok(g) => g,
            Err(err) => {
                if let Some(d) = &self.debug {
                    d(&format!(
                        "environment {} of {}: not looked up ({err}), so it is trusted",
                        go_quote(name),
                        self.repo
                    ));
                }
                return None;
            }
        };
        let of =
            if job.id.value.is_empty() { "the job".to_string() } else { format!("job {}", go_quote(&job.id.value)) };
        match gate {
            EnvironmentGate::None => Some(format!(
                "the environment {} of {of} has no required reviewers, so no one has to approve the run",
                go_quote(name)
            )),
            EnvironmentGate::Missing => Some(format!(
                "the environment {} of {of} does not exist in {} (GitHub creates it without protection when the job runs), so no one has to approve the run",
                go_quote(name),
                self.repo
            )),
            EnvironmentGate::Unknown | EnvironmentGate::Reviewers => None,
        }
    }
}

/// `(*environmentGates).noGate` on a value which may be nil: `None` trusts every environment.
pub fn no_gate(gates: Option<&EnvironmentGates>, job: &Job) -> Option<String> {
    gates?.no_gate(job)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn job(src: &str) -> Job {
        let (w, errs) = jactionlint_workflow::parse(src);
        assert!(errs.is_empty(), "{errs:?}");
        w.unwrap().jobs.unwrap().swap_remove("j").unwrap()
    }

    #[test]
    fn messages() {
        let j = job(
            "on: push\njobs:\n  j:\n    runs-on: ubuntu-latest\n    environment: prod\n    steps:\n      - run: a\n",
        );
        let gates = |g: EnvironmentGate| {
            EnvironmentGates::with_lookup(
                "o/r",
                Box::new(move |o, r, n| {
                    assert_eq!((o, r, n), ("o", "r", "prod"));
                    Ok(g)
                }),
                None,
            )
        };
        assert_eq!(
            gates(EnvironmentGate::None).no_gate(&j).as_deref(),
            Some("the environment \"prod\" of job \"j\" has no required reviewers, so no one has to approve the run")
        );
        assert_eq!(
            gates(EnvironmentGate::Missing).no_gate(&j).as_deref(),
            Some(
                "the environment \"prod\" of job \"j\" does not exist in o/r (GitHub creates it without protection when the job runs), so no one has to approve the run"
            )
        );
        assert_eq!(gates(EnvironmentGate::Reviewers).no_gate(&j), None);
        let failing = EnvironmentGates::with_lookup("o/r", Box::new(|_, _, _| Err("offline".into())), None);
        assert_eq!(failing.no_gate(&j), None);
        assert_eq!(no_gate(None, &j), None);
        let plain = job("on: push\njobs:\n  j:\n    runs-on: ubuntu-latest\n    steps:\n      - run: a\n");
        assert_eq!(gates(EnvironmentGate::None).no_gate(&plain), None);
    }
}
