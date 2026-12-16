//! The other workflows of the project, which the rules that look at the workflows a `workflow_run` event waits for
//! and at the callers of a reusable workflow or a composite action read (`siblingWorkflows` of untrusted_helpers.go,
//! `readWorkflowNames` of rule_workflow_run.go and the call index of untrusted_checkout_callers.go).
//!
//! v2 reads them once for the files linted in one run (`LocalActionsCache.siblings`). The port of
//! `LocalActionsCache` is not done yet, so each rule reads them once for its file, when it first asks, as v2 does
//! with a nil `*siblingWorkflows`.

use std::collections::{HashMap, HashSet};
use std::fs;
use std::sync::OnceLock;

use jactionlint_config::gopath;
use jactionlint_core::gofmt::go_to_lower;
use jactionlint_workflow::ast::{Exec, Workflow};
use jactionlint_workflow::graph::{NodeKind, local_target};
use jactionlint_yaml::Kind;

use super::conditions::trusted_upstream_event;
use crate::support::posture::flatten_steps;

/// `upstreamFacts`: what is known of the events of a workflow that a `workflow_run` event can wait for.
pub type UpstreamFacts = u8;
/// `upstreamTrusted`: only events that people with write access cause.
pub const UPSTREAM_TRUSTED: UpstreamFacts = 1;
/// `upstreamPROnly`: only pull request events.
pub const UPSTREAM_PR_ONLY: UpstreamFacts = 2;

/// `callRef`: a call of a local reusable workflow or composite action in a workflow of the project.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct CallRef {
    /// The workflow, relative to the root of the project with "/".
    pub file: String,
    /// The key of the job in `jobs`.
    pub job: String,
    /// The index among `flatten_steps(job.steps)`, `None` for a job that calls a reusable workflow.
    pub step: Option<usize>,
}

/// `siblingScan`: what one read of the workflows of the project gives.
#[derive(Debug, Default)]
struct SiblingScan {
    /// The calls of local reusable workflows and actions, by the key of the callee ("w:path" or "a:dir").
    refs: HashMap<String, Vec<CallRef>>,
    /// The facts of the workflows by their lower-cased names; `None` when they could not be determined.
    by_name: Option<HashMap<String, UpstreamFacts>>,
}

/// `workflowNames`: the names of the workflows of a project, lower-cased so that the check is lenient about letter
/// case. `None` when they could not be determined reliably (a workflow file could not be read or parsed, or a name
/// is dynamic).
pub type WorkflowNames = Option<HashSet<String>>;

/// `siblingWorkflows`: the workflows of the project, read when a rule first asks.
#[derive(Debug, Default)]
pub struct SiblingWorkflows {
    root: Option<String>,
    scan: OnceLock<SiblingScan>,
    names: OnceLock<WorkflowNames>,
}

impl SiblingWorkflows {
    /// The workflows of the project in the directory, `None` when the file is in no project.
    pub fn new(root: Option<&str>) -> SiblingWorkflows {
        SiblingWorkflows { root: root.map(str::to_string), ..Default::default() }
    }

    /// The root of the project.
    pub fn root(&self) -> Option<&str> {
        self.root.as_deref()
    }

    fn scanned(&self) -> &SiblingScan {
        self.scan.get_or_init(|| read_siblings(self.root.as_deref()))
    }

    /// `parsed`: for the workflows of the project by their lower-cased names, whether they have events and all of
    /// them are trusted ones (for all the workflows of a name that several have). `None` when they could not be
    /// determined: a file that cannot be read or parsed, or a name with an expression.
    pub fn parsed(&self) -> Option<&HashMap<String, UpstreamFacts>> {
        self.scanned().by_name.as_ref()
    }

    /// `callRefs`: the calls of the callee, by its key.
    pub fn call_refs(&self, key: &str) -> &[CallRef] {
        self.scanned().refs.get(key).map_or(&[], Vec::as_slice)
    }

    /// `names`: the names of the workflows of the project (see [`read_workflow_names`]).
    pub fn names(&self) -> &WorkflowNames {
        self.names.get_or_init(|| match &self.root {
            Some(root) => read_workflow_names(&workflows_dir(root), root),
            None => None,
        })
    }
}

/// `Project.WorkflowsDir`.
pub fn workflows_dir(root: &str) -> String {
    gopath::join(&[root, ".github", "workflows"])
}

/// The names of the entries of the directory, sorted as `os.ReadDir` sorts them, with whether each is a directory
/// (not following a link).
fn read_dir_sorted(dir: &str) -> Option<Vec<(String, bool)>> {
    let mut entries: Vec<(String, bool)> = fs::read_dir(dir)
        .ok()?
        .filter_map(Result::ok)
        .map(|e| (e.file_name().to_string_lossy().into_owned(), e.file_type().is_ok_and(|t| t.is_dir())))
        .collect();
    entries.sort();
    Some(entries)
}

/// `filepath.Ext` is ".yml" or ".yaml".
fn yaml_ext(name: &str) -> bool {
    let ext = name.rfind('.').map_or("", |i| &name[i..]);
    ext == ".yml" || ext == ".yaml"
}

/// Reads and parses a workflow file as the linter does, `None` when it cannot be read or is not YAML.
pub fn parse_workflow_file(path: &str) -> std::io::Result<Option<Workflow>> {
    let b = fs::read(path)?;
    let Ok(text) = jactionlint_yaml::decode_first_document(&b) else { return Ok(None) };
    Ok(jactionlint_workflow::parse(&text).0)
}

/// `readWorkflowNames`: the names of the workflows in the directory: their `name:`, or the path of the file
/// relative to the root of the repository when they have none, which is what GitHub uses.
pub fn read_workflow_names(dir: &str, root: &str) -> WorkflowNames {
    let entries = read_dir_sorted(dir)?;
    let mut names = HashSet::new();
    for (n, is_dir) in entries {
        if is_dir || !yaml_ext(&n) {
            continue;
        }
        let p = gopath::join(&[dir, &n]);
        let b = fs::read(&p).ok()?;
        let text = jactionlint_yaml::decode_first_document(&b).ok()?;
        let doc = jactionlint_yaml::load(&text).ok()?;
        if doc.root.kind != Kind::Document || doc.root.content.len() != 1 {
            return None;
        }
        let m = &doc.root.content[0];
        if m.kind != Kind::Mapping {
            return None;
        }
        let mut name = None;
        for kv in m.content.chunks(2) {
            if kv.len() == 2 && jactionlint_core::gofmt::go_equal_fold(&kv[0].value, "name") {
                if kv[1].kind != Kind::Scalar {
                    return None;
                }
                name = Some(kv[1].value.clone());
                break;
            }
        }
        let name = match name {
            Some(n) if !n.is_empty() => {
                if n.contains("${{") {
                    return None;
                }
                n
            }
            // When no name is given, GitHub uses the file path relative to the repository root
            _ => gopath::rel_slash(root, &p)?,
        };
        names.insert(go_to_lower(&name));
    }
    Some(names)
}

/// `readSiblings`: reads and parses the workflows of the project once, and keeps from each the calls of local
/// workflows and actions (see `addCallRefs`) and the facts about its events (see [`SiblingWorkflows::parsed`]).
fn read_siblings(root: Option<&str>) -> SiblingScan {
    let mut scan = SiblingScan::default();
    let Some(root) = root else { return scan };
    let dir = workflows_dir(root);
    let Some(entries) = read_dir_sorted(&dir) else { return scan };
    let mut by_name = HashMap::new();
    let mut parse_ok = true; // the facts stop at the first workflow that cannot be read; the calls go on with the others
    for (n, is_dir) in entries {
        if is_dir || !yaml_ext(&n) {
            continue;
        }
        let p = gopath::join(&[&dir, &n]);
        let w = match parse_workflow_file(&p) {
            Ok(Some(w)) => w,
            Ok(None) | Err(_) => {
                parse_ok = false;
                continue;
            }
        };
        let rel = gopath::rel_slash(root, &p);
        if parse_ok {
            let name = match &w.name {
                Some(n) if !n.value.is_empty() => n.value.clone(),
                _ => rel.clone().unwrap_or_default(),
            };
            if name.contains("${{") {
                parse_ok = false;
            } else {
                let on = w.on.as_deref().unwrap_or_default();
                let mut facts = if on.is_empty() { 0 } else { UPSTREAM_TRUSTED | UPSTREAM_PR_ONLY };
                for e in on {
                    if !trusted_upstream_event(e.event_name()) {
                        facts &= !UPSTREAM_TRUSTED;
                    }
                    if !e.event_name().starts_with("pull_request") {
                        facts &= !UPSTREAM_PR_ONLY;
                    }
                }
                // workflows with the same name are all started by a `workflow_run` that waits for it: what holds
                // for the name holds for each of them. v2 keeps the facts of the last one.
                *by_name.entry(go_to_lower(&name)).or_insert(facts) &= facts;
            }
        }
        if let Some(rel) = rel {
            add_call_refs(&mut scan.refs, &rel, &w);
        }
    }
    sort_call_refs(&mut scan.refs);
    if parse_ok {
        scan.by_name = Some(by_name);
    }
    scan
}

/// `addCallRefs`: adds the calls of local workflows and actions in the jobs of the workflow, which is the file
/// relative to the root of the project with "/", to the index by the key of the callee.
fn add_call_refs(refs: &mut HashMap<String, Vec<CallRef>>, file: &str, w: &Workflow) {
    for (id, j) in w.jobs.iter().flatten() {
        if let Some(t) = j.workflow_call.as_ref().and_then(|c| c.uses.as_ref()).and_then(|u| local_target(&u.value))
            && t.kind == NodeKind::Workflow
        {
            refs.entry(format!("w:{}", t.path)).or_default().push(CallRef {
                file: file.to_string(),
                job: id.clone(),
                step: None,
            });
        }
        for (i, s) in flatten_steps(j.steps.as_deref().unwrap_or_default()).into_iter().enumerate() {
            if let Some(Exec::Action(a)) = &s.exec
                && let Some(u) = &a.uses
                && let Some(t) = local_target(&u.value)
                && t.kind == NodeKind::Action
            {
                refs.entry(format!("a:{}", t.path)).or_default().push(CallRef {
                    file: file.to_string(),
                    job: id.clone(),
                    step: Some(i),
                });
            }
        }
    }
}

/// `sortCallRefs`: puts the calls of each callee in the order of the file, the job and the step: the calls of one
/// workflow are next to each other.
fn sort_call_refs(refs: &mut HashMap<String, Vec<CallRef>>) {
    for rs in refs.values_mut() {
        // a job that calls a reusable workflow (-1 in v2) comes before the steps of a job with the same key
        rs.sort_by(|a, b| {
            (&a.file, &a.job, a.step.map(|s| s as i64).unwrap_or(-1)).cmp(&(
                &b.file,
                &b.job,
                b.step.map(|s| s as i64).unwrap_or(-1),
            ))
        });
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn unnamed_workflows_are_named_by_their_slash_path() {
        // GitHub names a workflow without `name:` by its path with `/`, also when the linter runs on Windows
        let root = std::env::temp_dir().join(format!("jactionlint-siblings-{}", std::process::id()));
        let _ = fs::remove_dir_all(&root);
        let wf = root.join(".github").join("workflows");
        fs::create_dir_all(&wf).unwrap();
        fs::write(wf.join("Build.yml"), "on: push\njobs:\n  b:\n    uses: ./.github/workflows/named.yml\n").unwrap();
        fs::write(
            wf.join("named.yml"),
            "name: Named\non: push\njobs:\n  b:\n    runs-on: ubuntu-latest\n    steps:\n      - run: x\n",
        )
        .unwrap();
        let root_s = root.to_string_lossy().into_owned();
        let names = read_workflow_names(&workflows_dir(&root_s), &root_s).unwrap();
        let mut names: Vec<_> = names.into_iter().collect();
        names.sort();
        assert_eq!(names, [".github/workflows/build.yml", "named"]);
        let scan = read_siblings(Some(&root_s));
        let calls = &scan.refs["w:.github/workflows/named.yml"];
        assert_eq!(calls[0].file, ".github/workflows/Build.yml");
        assert_eq!(
            scan.by_name.unwrap().keys().cloned().collect::<HashSet<_>>(),
            HashSet::from([".github/workflows/build.yml".to_string(), "named".to_string()])
        );
        fs::remove_dir_all(&root).unwrap();
    }
}
