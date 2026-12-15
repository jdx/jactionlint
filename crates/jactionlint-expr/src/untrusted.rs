//! The checker of untrusted inputs in expressions (expr_insecure.go).

use std::collections::HashMap;
use std::sync::{Arc, OnceLock};

use super::ExprError;
use super::ast::ExprNode;
use super::lexer::Token;
use jactionlint_core::gofmt::{go_quote, go_to_lower, sorted_quotes};

fn is_safe_func_call(callee: &str) -> bool {
    let c = go_to_lower(callee);
    c == "contains" || c == "startswith" || c == "endswith"
}

/// How names of contexts and properties are compared (`normalizeContextName`). GitHub reads them
/// case-insensitively, so `github.event.issue.Title` is the title, and the tables of untrusted inputs are in lower
/// case.
pub fn normalize_context_name(name: &str) -> String {
    go_to_lower(name)
}

/// A tree of properties which are untrusted (`UntrustedInputMap`). A node without children is an untrusted input;
/// `*` is the elements of an array.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct UntrustedInputMap {
    pub name: String,
    /// `None` for a leaf.
    pub children: Option<Vec<UntrustedInputMap>>,
}

impl UntrustedInputMap {
    /// A node of the tree (`NewUntrustedInputMap`). Without children it is a leaf.
    pub fn new(name: &str, children: Vec<UntrustedInputMap>) -> UntrustedInputMap {
        UntrustedInputMap { name: name.to_string(), children: if children.is_empty() { None } else { Some(children) } }
    }

    /// A leaf.
    pub fn leaf(name: &str) -> UntrustedInputMap {
        UntrustedInputMap::new(name, Vec::new())
    }
}

/// A node of the trees, stored in an arena so that the checker can follow parents to build paths.
#[derive(Debug, Clone)]
struct Node {
    name: String,
    parent: Option<usize>,
    children: Option<HashMap<String, usize>>,
}

/// The roots of the search of untrusted inputs, one per context name (`UntrustedInputSearchRoots`).
#[derive(Debug, Clone, Default)]
pub struct UntrustedInputSearchRoots {
    nodes: Vec<Node>,
    roots: HashMap<String, usize>,
}

impl UntrustedInputSearchRoots {
    pub fn new() -> UntrustedInputSearchRoots {
        UntrustedInputSearchRoots::default()
    }

    /// Adds a root, which replaces the root of the same name (`AddRoot`).
    pub fn add_root(&mut self, m: UntrustedInputMap) {
        let name = m.name.clone();
        let id = self.add(m, None);
        self.roots.insert(name, id);
    }

    fn add(&mut self, m: UntrustedInputMap, parent: Option<usize>) -> usize {
        let id = self.nodes.len();
        self.nodes.push(Node { name: m.name, parent, children: None });
        if let Some(children) = m.children {
            let mut map = HashMap::with_capacity(children.len());
            for c in children {
                let name = c.name.clone();
                let cid = self.add(c, Some(id));
                map.insert(name, cid);
            }
            self.nodes[id].children = Some(map);
        }
        id
    }

    /// The node of the root of the context (`BuiltinUntrustedInputs[name]`). The name must be normalized.
    pub fn root(&self, name: &str) -> Option<usize> {
        self.roots.get(name).copied()
    }

    /// The child of the node with the property name (`findObjectProp`).
    pub fn find_object_prop(&self, id: usize, name: &str) -> Option<usize> {
        self.nodes[id].children.as_ref()?.get(&normalize_context_name(name)).copied()
    }

    /// The child `*` of the node, the elements of an array (`findArrayElem`).
    pub fn find_array_elem(&self, id: usize) -> Option<usize> {
        self.find_object_prop(id, "*")
    }

    /// The children of the node sorted by name, `None` for a leaf (`Children` of the Go map).
    pub fn children(&self, id: usize) -> Option<Vec<usize>> {
        let c = self.nodes[id].children.as_ref()?;
        let mut v: Vec<(&String, usize)> = c.iter().map(|(n, i)| (n, *i)).collect();
        v.sort();
        Some(v.into_iter().map(|(_, i)| i).collect())
    }

    /// The path like `github.event.commits.*.body` of the node (`String`).
    pub fn path(&self, id: usize) -> String {
        let n = &self.nodes[id];
        match n.parent {
            Some(p) if !self.nodes[p].name.is_empty() => format!("{}.{}", self.path(p), n.name),
            _ => n.name.clone(),
        }
    }
}

/// The untrusted inputs of GitHub (`BuiltinUntrustedInputs`).
/// - https://securitylab.github.com/research/github-actions-untrusted-input/
/// - https://docs.github.com/en/actions/reference/security/secure-use#good-practices-for-mitigating-script-injection-attacks
/// - https://github.com/github/codeql/blob/main/javascript/ql/src/experimental/Security/CWE-094/ExpressionInjection.ql
pub fn builtin_untrusted_inputs() -> &'static Arc<UntrustedInputSearchRoots> {
    static ROOTS: OnceLock<Arc<UntrustedInputSearchRoots>> = OnceLock::new();
    ROOTS.get_or_init(|| {
        let m = UntrustedInputMap::new;
        let l = UntrustedInputMap::leaf;
        let author_committer =
            || vec![m("author", vec![l("email"), l("name")]), m("committer", vec![l("email"), l("name")])];
        let head_commit = |name: &str| {
            let mut c = vec![l("message")];
            c.extend(author_committer());
            m(name, c)
        };
        let mut roots = UntrustedInputSearchRoots::new();
        roots.add_root(m(
            "github",
            vec![
                m(
                    "event",
                    vec![
                        m("issue", vec![l("title"), l("body")]),
                        m(
                            "pull_request",
                            vec![
                                l("title"),
                                l("body"),
                                m(
                                    "head",
                                    vec![l("ref"), l("label"), m("repo", vec![l("default_branch"), l("description")])],
                                ),
                            ],
                        ),
                        m("comment", vec![l("body")]),
                        m("review", vec![l("body")]),
                        m("review_comment", vec![l("body")]),
                        m("pages", vec![m("*", vec![l("page_name")])]),
                        m("commits", vec![head_commit("*")]),
                        head_commit("head_commit"),
                        m("discussion", vec![l("title"), l("body")]),
                        m(
                            "workflow_run",
                            vec![
                                l("head_branch"),
                                l("display_title"),
                                head_commit("head_commit"),
                                m("pull_requests", vec![m("*", vec![m("head", vec![l("ref")])])]),
                                m("head_repository", vec![l("description"), m("owner", vec![l("login")])]),
                            ],
                        ),
                    ],
                ),
                l("head_ref"),
            ],
        ));
        Arc::new(roots)
    })
}

/// The checker of untrusted inputs in a syntax tree (`UntrustedInputChecker`). It follows property accesses,
/// index accesses and object filters and reports the paths which reach untrusted inputs. The index of an index
/// access must be visited before its operand.
#[derive(Debug, Clone)]
pub struct UntrustedInputChecker {
    roots: Arc<UntrustedInputSearchRoots>,
    filtering_object: bool,
    cur: Vec<usize>,
    start: Option<Token>,
    errs: Vec<ExprError>,
    safe_calls: usize,
}

impl UntrustedInputChecker {
    pub fn new(roots: Arc<UntrustedInputSearchRoots>) -> UntrustedInputChecker {
        UntrustedInputChecker {
            roots,
            filtering_object: false,
            cur: Vec::new(),
            start: None,
            errs: Vec::new(),
            safe_calls: 0,
        }
    }

    fn reset(&mut self) {
        self.start = None;
        self.filtering_object = false;
        self.cur.clear();
    }

    fn on_var(&mut self, name: &str, tok: &Token) {
        // Find the root context (only "github" exists)
        let Some(&c) = self.roots.roots.get(&normalize_context_name(name)) else {
            return;
        };
        self.start = Some(tok.clone());
        self.cur.push(c);
    }

    fn on_prop_access(&mut self, name: &str) {
        let roots = &self.roots;
        self.cur = self.cur.iter().filter_map(|&c| roots.find_object_prop(c, name)).collect();
    }

    fn on_index_access(&mut self) {
        if self.filtering_object {
            self.filtering_object = false;
            return; // For example, `github.event.*.body[0]` is `github.event.commits[0].body`
        }
        let roots = &self.roots;
        self.cur = self.cur.iter().filter_map(|&c| roots.find_array_elem(c)).collect();
    }

    fn on_object_filter(&mut self) {
        self.filtering_object = true;
        let roots = &self.roots;
        let mut next = Vec::with_capacity(self.cur.len());
        let mut appended = Vec::new();
        for &c in &self.cur {
            // The object filter of arrays
            if let Some(e) = roots.find_array_elem(c) {
                next.push(e);
                continue;
            }
            // The object filter of objects: all the children
            let Some(children) = &roots.nodes[c].children else {
                continue; // a leaf
            };
            let mut ids = children.values().copied();
            if let Some(first) = ids.next() {
                next.push(first);
            }
            appended.extend(ids);
        }
        next.extend(appended);
        self.cur = next;
    }

    fn end(&mut self) {
        let inputs: Vec<String> = self
            .cur
            .iter()
            .filter(|&&c| self.roots.nodes[c].children.is_none()) // a leaf
            .map(|&c| self.roots.path(c))
            .collect();

        if let Some(start) = &self.start {
            if inputs.len() == 1 {
                self.errs.push(ExprError::at_token(
                    "template-injection",
                    start,
                    format!(
                        "{} is potentially untrusted. avoid using it directly in inline scripts. instead, pass it through an environment variable. see https://docs.github.com/en/actions/reference/security/secure-use#good-practices-for-mitigating-script-injection-attacks for more details",
                        go_quote(&inputs[0])
                    ),
                ));
            } else if inputs.len() > 1 {
                // The expression extracts several properties with an object filter
                self.errs.push(ExprError::at_token(
                    "template-injection",
                    start,
                    format!(
                        "object filter extracts potentially untrusted properties {}. avoid using the value directly in inline scripts. instead, pass the value through an environment variable. see https://docs.github.com/en/actions/reference/security/secure-use#good-practices-for-mitigating-script-injection-attacks for more details",
                        sorted_quotes(&inputs)
                    ),
                ));
            }
        }

        self.reset();
    }

    /// Called when a node is entered, before its children.
    pub fn on_visit_node_enter(&mut self, n: &ExprNode) {
        if let ExprNode::FuncCall { callee, .. } = n
            && is_safe_func_call(callee)
        {
            self.safe_calls += 1;
        }
    }

    /// Called when a node is left, after its children.
    pub fn on_visit_node_leave(&mut self, n: &ExprNode) {
        // Nothing is checked inside the call of a safe function
        if self.safe_calls > 0 {
            if let ExprNode::FuncCall { callee, .. } = n
                && is_safe_func_call(callee)
            {
                self.safe_calls -= 1;
            }
            return;
        }

        match n {
            ExprNode::Variable { name, tok } => {
                self.end();
                self.on_var(name, tok);
            }
            ExprNode::ObjectDeref { property, .. } => self.on_prop_access(property),
            ExprNode::IndexAccess { index, .. } => {
                if let ExprNode::String { value, .. } = &**index {
                    // github['event']['issue']['title']
                    self.on_prop_access(value);
                } else {
                    self.on_index_access();
                }
            }
            ExprNode::ArrayDeref { .. } => self.on_object_filter(),
            _ => self.end(),
        }
    }

    /// Called after the whole tree was visited, for an untrusted input at the root of the expression.
    pub fn on_visit_end(&mut self) {
        self.end();
    }

    /// The errors which were found.
    pub fn errs(&self) -> &[ExprError] {
        &self.errs
    }

    /// Resets the state for a new tree.
    pub fn init(&mut self) {
        self.errs.clear();
        self.safe_calls = 0;
        self.reset();
    }
}
