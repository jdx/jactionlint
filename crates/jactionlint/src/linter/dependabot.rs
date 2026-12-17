//! The checks of the Dependabot configuration (`checkDependabot` of dependabot.go) and of the Actions lock file
//! (`checkActionsLock` of rule_actions_lock.go), and the lock file of a repository as the rules of workflows read it
//! (`actionsLockOf`, `lockWorkflowsOf` of actions_lock.go).

use std::collections::{BTreeSet, HashSet, VecDeque};
use std::sync::{Arc, OnceLock};

use jactionlint_config::gopath;
use jactionlint_core::Error;
use jactionlint_core::time::Instant;
use jactionlint_dependabot::actions_lock::ACTIONS_LOCK_PATH;
use jactionlint_dependabot::{ActionsLock, parse_dependabot};
use jactionlint_rules::dependabot::{DependabotRuleContext, DependabotVisitor, new_dependabot_rules};
use jactionlint_workflow::graph::{CallGraph, GraphNode, NodeKind};

use super::{Cfg, IgnoreContext, Linter, SharedBaseline};
use crate::project::Project;

/// The lock file of a repository, read once (`actionsLockSlot`).
pub(super) type LockSlot = Arc<OnceLock<Option<Arc<ActionsLock>>>>;

impl Linter {
    /// `actionsLockOf`: the Actions lock file of the repository, read once. `None` when it has none.
    pub(super) fn actions_lock_of(&self, p: &Project) -> Option<Arc<ActionsLock>> {
        let slot: LockSlot = self.locks.lock().unwrap().entry(p.root_dir().to_string()).or_default().clone();
        slot.get_or_init(|| ActionsLock::read(&gopath::join(&[p.root_dir(), ACTIONS_LOCK_PATH])).map(Arc::new)).clone()
    }

    /// `lockWorkflowsOf`: the workflows which run the action of the file, directly or through other actions, for the
    /// lock file. Empty when the repository has no usable lock file.
    pub(super) fn lock_workflows_of(&self, p: &Project, graph: Option<&CallGraph>, file: &str) -> Vec<String> {
        if !self.actions_lock_of(p).is_some_and(|l| l.usable()) {
            return Vec::new();
        }
        let rel = jactionlint_rules::rules::actions_lock::workflow_key_of(p.root_dir(), &self.abs_file_path(file));
        match graph {
            Some(g) if !rel.is_empty() => workflows_running(g, &gopath::slash_dir(&rel)),
            _ => Vec::new(),
        }
    }

    /// `checkDependabot`: the findings of a Dependabot configuration file.
    pub(super) fn check_dependabot(
        &self,
        path: &str,
        content: &[u8],
        project: Option<&Arc<Project>>,
        cfg: &Cfg,
        bl: Option<&Arc<SharedBaseline>>,
        start: Instant,
    ) -> Result<Vec<Error>, String> {
        let (d, mut all) = match jactionlint_yaml::decode_first_document(content) {
            Ok(text) => parse_dependabot(&text),
            Err(e) => (
                None,
                vec![Error::new(
                    "syntax-check",
                    "yaml-syntax",
                    e.line,
                    e.column,
                    format!("could not parse as YAML: {}", e.message),
                )],
            ),
        };
        self.log(&format!("Found {} parse errors in {} ms for {path}", all.len(), start.elapsed().as_millis()));

        if let Some(d) = &d {
            let dbg = self.debug_log();
            let graph = project.map(|p| self.call_graph_of(p));
            let ctx = DependabotRuleContext {
                path,
                project_root: project.map(|p| p.root_dir()),
                graph: graph.as_ref().and_then(|g| g.get()),
                config: cfg.clone(),
                src: content,
            };
            let mut rules = new_dependabot_rules(&ctx);
            if let Some(hook) = &self.on_dependabot_rules_created {
                rules = hook(rules);
            }
            for r in rules.iter_mut() {
                r.base_mut().enable_debug(dbg.clone());
                if let Some(c) = cfg {
                    r.base_mut().set_config(c.clone());
                }
            }
            {
                let mut v = DependabotVisitor::new();
                for r in rules.iter_mut() {
                    v.add_pass(r.as_mut());
                }
                if let Some(d) = &dbg {
                    v.enable_debug(d.clone());
                }
                if let Err(e) = v.visit(d) {
                    self.debug(&format!("Error occurred while visiting Dependabot syntax tree: {e}"));
                    return Err(e);
                }
            }
            for r in rules.iter_mut() {
                let errs = r.base_mut().take_errs();
                self.debug(&format!("{} found {} errors", r.base().name(), errs.len()));
                all.extend(errs);
            }
        }

        let ic = IgnoreContext { project: project.cloned(), scopes: None, skipped: BTreeSet::new(), finding: None };
        Ok(self.finish_check(path, content, all, cfg, bl, start, false, Some(&ic)))
    }

    /// `checkActionsLock`: the findings of the Actions lock file. The fixes which prune the stale entries are attached
    /// after the ignores (`attachPruneFixes`): an entry whose finding an ignore dropped stays.
    pub(super) fn check_actions_lock(
        &self,
        path: &str,
        content: &[u8],
        project: Option<&Arc<Project>>,
        cfg: &Cfg,
        bl: Option<&Arc<SharedBaseline>>,
        start: Instant,
    ) -> Result<Vec<Error>, String> {
        let graph = project.map(|p| self.call_graph_of(p));
        let (errs, prunes) = jactionlint_rules::rules::actions_lock::check_lock_file(
            path,
            content,
            project.map(|p| p.root_dir()),
            graph.as_ref().and_then(|g| g.get()),
            cfg.as_ref(),
            &|| self.online_session(cfg),
        )?;
        self.log(&format!("Found {} errors in {} ms for {path}", errs.len(), start.elapsed().as_millis()));
        let ic = IgnoreContext { project: project.cloned(), scopes: None, skipped: BTreeSet::new(), finding: None };
        let mut out = self.finish_check(path, content, errs, cfg, bl, start, false, Some(&ic));
        prunes.attach(&mut out);
        Ok(out)
    }
}

/// `workflowsRunning`: the workflows which run the action in the directory, through the actions which run it, sorted.
pub(super) fn workflows_running(g: &CallGraph, dir: &str) -> Vec<String> {
    let start = GraphNode::action(gopath::slash_clean(dir));
    let mut seen: HashSet<GraphNode> = HashSet::from([start.clone()]);
    let mut queue = VecDeque::from([start]);
    let mut out = Vec::new();
    while let Some(n) = queue.pop_front() {
        for from in g.callers(&n) {
            if !seen.insert(from.clone()) {
                continue;
            }
            if from.kind == NodeKind::Workflow {
                out.push(from.path.clone());
            } else {
                queue.push_back(from.clone());
            }
        }
    }
    out.sort();
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn workflows_running_an_action() {
        // The nodes of the call graph use `/`; the directory is cleaned as path.Clean does, also on Windows
        let root = std::env::temp_dir().join(format!("jactionlint-workflows-running-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&root);
        let wf = root.join(".github").join("workflows");
        let a = root.join(".github").join("actions").join("a");
        std::fs::create_dir_all(&wf).unwrap();
        std::fs::create_dir_all(&a).unwrap();
        std::fs::write(
            wf.join("ci.yml"),
            "on: push\njobs:\n  j:\n    runs-on: ubuntu-latest\n    steps:\n      - uses: ./.github/actions/a\n",
        )
        .unwrap();
        std::fs::write(a.join("action.yml"), "name: a\ndescription: a\nruns:\n  using: composite\n  steps: []\n")
            .unwrap();
        let g = CallGraph::new(&root.to_string_lossy());
        assert_eq!(workflows_running(&g, ".github/actions/a"), [".github/workflows/ci.yml"]);
        assert_eq!(workflows_running(&g, "./.github/actions/a/"), [".github/workflows/ci.yml"]);
        std::fs::remove_dir_all(&root).unwrap();
    }
}
