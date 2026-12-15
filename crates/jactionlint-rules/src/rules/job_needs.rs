//! The port of rule_job_needs.go: the job IDs of `needs:`, which must exist and must not depend on each other in a
//! cycle. <https://docs.github.com/en/actions/learn-github-actions/workflow-syntax-for-github-actions#jobsjob_idneeds>

use std::collections::HashMap;

use jactionlint_core::gofmt::{go_quote, go_to_lower};
use jactionlint_workflow::ast::{Job, Pos, Workflow};

use crate::pass::{Pass, VisitResult};
use crate::rule::{ActionScope, Rule, RuleBase, RuleFactory};

#[derive(Clone, Copy, PartialEq, Eq)]
enum NodeStatus {
    New,
    Active,
    Finished,
}

/// `jobNode`. The nodes are kept in a list and refer to each other by index.
struct JobNode {
    id: String,
    needs: Vec<String>,
    resolved: Vec<usize>,
    status: NodeStatus,
    pos: Pos,
}

/// `RuleJobNeeds`.
pub struct RuleJobNeeds {
    base: RuleBase,
    nodes: Vec<JobNode>,
    /// The index of each node by its ID. v2 keeps the nodes in a Go map, which it visits in a random order; the port
    /// visits them in the order of the file.
    index: HashMap<String, usize>,
}

impl RuleJobNeeds {
    pub fn new() -> RuleJobNeeds {
        RuleJobNeeds {
            base: RuleBase::new(
                "job-needs",
                "Checks for job IDs in \"needs:\". Undefined IDs and cyclic dependencies are checked",
            ),
            nodes: Vec::new(),
            index: HashMap::new(),
        }
    }

    /// `collectCycle`.
    fn collect_cycle(&self, src: usize, edges: &mut HashMap<usize, usize>) -> bool {
        for &dest in &self.nodes[src].resolved {
            if self.nodes[dest].status != NodeStatus::Active {
                continue;
            }
            edges.insert(src, dest);
            if edges.contains_key(&dest) {
                return true;
            }
            if self.collect_cycle(dest, edges) {
                return true;
            }
            edges.remove(&src);
        }
        false
    }

    /// `detectFirstCycle`.
    fn detect_first_cycle(&mut self) -> Option<(usize, usize)> {
        for v in 0..self.nodes.len() {
            if self.nodes[v].status == NodeStatus::New
                && let Some(e) = self.detect_cyclic_node(v)
            {
                return Some(e);
            }
        }
        None
    }

    /// `detectCyclicNode`.
    fn detect_cyclic_node(&mut self, v: usize) -> Option<(usize, usize)> {
        self.nodes[v].status = NodeStatus::Active;
        for i in 0..self.nodes[v].resolved.len() {
            let w = self.nodes[v].resolved[i];
            match self.nodes[w].status {
                NodeStatus::Active => return Some((v, w)),
                NodeStatus::New => {
                    if let Some(e) = self.detect_cyclic_node(w) {
                        return Some(e);
                    }
                }
                NodeStatus::Finished => {}
            }
        }
        self.nodes[v].status = NodeStatus::Finished;
        None
    }
}

impl Default for RuleJobNeeds {
    fn default() -> RuleJobNeeds {
        RuleJobNeeds::new()
    }
}

impl Pass for RuleJobNeeds {
    fn visit_job_pre(&mut self, n: &Job) -> VisitResult {
        let mut needs: Vec<String> = Vec::new();
        for j in n.needs.iter().flatten() {
            let id = go_to_lower(&j.value);
            if needs.contains(&id) {
                self.base.report_id(
                    "duplicate-job-needs",
                    j.pos,
                    format!(
                        "job ID {} duplicates in \"needs\" section. note that job ID is case insensitive",
                        go_quote(&j.value)
                    ),
                );
                continue;
            }
            if !id.is_empty() {
                // The keys of the jobs are lower-cased since job IDs are case insensitive, so are the needs
                needs.push(id);
            }
        }

        let id = go_to_lower(&n.id.value);
        if id.is_empty() {
            return Ok(());
        }
        let node = JobNode { id: id.clone(), needs, resolved: Vec::new(), status: NodeStatus::New, pos: n.id.pos };
        match self.index.get(&id) {
            Some(&i) => {
                self.base.report_id(
                    "duplicate-job-id",
                    n.pos,
                    format!(
                        "job ID {} duplicates. previously defined at {}. note that job ID is case insensitive",
                        go_quote(&n.id.value),
                        self.nodes[i].pos
                    ),
                );
                self.nodes[i] = node;
            }
            None => {
                self.index.insert(id, self.nodes.len());
                self.nodes.push(node);
            }
        }
        Ok(())
    }

    fn visit_workflow_post(&mut self, _n: &Workflow) -> VisitResult {
        // Resolve the nodes
        let mut valid = true;
        for i in 0..self.nodes.len() {
            let mut resolved = Vec::with_capacity(self.nodes[i].needs.len());
            for dep in &self.nodes[i].needs {
                match self.index.get(dep) {
                    Some(&d) => resolved.push(d),
                    None => {
                        self.base.report_id(
                            "undefined-job-needs",
                            self.nodes[i].pos,
                            format!(
                                "job {} needs job {} which does not exist in this workflow",
                                go_quote(&self.nodes[i].id),
                                go_quote(dep)
                            ),
                        );
                        valid = false;
                    }
                }
            }
            self.nodes[i].resolved = resolved;
        }
        if !valid {
            return Ok(());
        }

        // Only the first cycle is detected even if there are several
        let Some((from, to)) = self.detect_first_cycle() else { return Ok(()) };
        let mut edges = HashMap::new();
        edges.insert(from, to);
        self.collect_cycle(to, &mut edges);

        // The cycle starts from the smallest position, so that the message is deterministic
        let mut start = from;
        for &n in edges.keys() {
            if self.nodes[n].pos.is_before(&self.nodes[start].pos) {
                start = n;
            }
        }

        let mut msg =
            String::from("cyclic dependencies in \"needs\" job configurations are detected. detected cycle is ");
        msg.push_str(&go_quote(&self.nodes[start].id));
        let mut to = edges[&start];
        loop {
            msg.push_str(" -> ");
            msg.push_str(&go_quote(&self.nodes[to].id));
            let from = to;
            to = edges[&to];
            if from == start {
                break;
            }
        }
        let pos = self.nodes[start].pos;
        self.base.report_id("cyclic-job-needs", pos, msg);
        Ok(())
    }
}

impl Rule for RuleJobNeeds {
    fn base(&self) -> &RuleBase {
        &self.base
    }
    fn base_mut(&mut self) -> &mut RuleBase {
        &mut self.base
    }
}

/// The factory of the rule, which `rule::PORTED` lists.
pub static FACTORY: RuleFactory = RuleFactory {
    name: "job-needs",
    ids: &["cyclic-job-needs", "duplicate-job-id", "duplicate-job-needs", "undefined-job-needs"],
    action: ActionScope::NotApplicable,
    action_except: &[],
    new: |_env| vec![Box::new(RuleJobNeeds::new())],
};

#[cfg(test)]
mod tests {
    use super::*;
    use crate::pass::Visitor;

    fn lint(src: &str) -> Vec<String> {
        let (w, errs) = jactionlint_workflow::parse(src);
        assert!(errs.is_empty(), "{errs:?}");
        let mut r = RuleJobNeeds::new();
        let mut v = Visitor::new();
        v.add_pass(&mut r);
        v.visit(&w.unwrap()).unwrap();
        r.base.take_errs().iter().map(|e| format!("{}:{}: {} [{}]", e.line, e.column, e.message, e.id)).collect()
    }

    const STEPS: &str = "    runs-on: ubuntu-latest\n    steps:\n      - run: echo\n";

    #[test]
    fn cycle() {
        let src = format!(
            "on: push\njobs:\n  a:\n    needs: [c]\n{STEPS}  b:\n    needs: [a]\n{STEPS}  c:\n    needs: [b]\n{STEPS}"
        );
        assert_eq!(
            lint(&src),
            [
                "3:3: cyclic dependencies in \"needs\" job configurations are detected. detected cycle is \"a\" -> \"c\" -> \"b\" -> \"a\" [cyclic-job-needs]"
            ]
        );
    }

    #[test]
    fn undefined_and_duplicate_needs() {
        let src = format!("on: push\njobs:\n  a:\n    needs: [b, B, x]\n{STEPS}  b:\n{STEPS}");
        assert_eq!(
            lint(&src),
            [
                "4:16: job ID \"B\" duplicates in \"needs\" section. note that job ID is case insensitive [duplicate-job-needs]",
                "3:3: job \"a\" needs job \"x\" which does not exist in this workflow [undefined-job-needs]",
            ]
        );
    }
}
