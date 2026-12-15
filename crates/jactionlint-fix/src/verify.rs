//! The check of a fix before it is written (fix_verify.go). After the edits of a pass are applied, the result must be
//! valid YAML and the parsed document must equal the original document except for the places the edits touch. A
//! fixer which builds YAML by hand and gets a quote or an indentation wrong then fails here, and the file is not
//! written.
//!
//! The check compares the parsed trees, not the text:
//!
//! - Comments, the order of the keys of a mapping and the way a scalar is written (plain, quoted, block) do not
//!   matter, but its type and value do: 'true' and true differ.
//! - Mappings are matched by key and sequences by the longest common subsequence of their items, so inserting a step
//!   is one added item and not a change of every step after it.
//! - Every difference must lie where an edit is: the old node must overlap the old range of an edit, or the new node
//!   must overlap the new range of an edit.
//!
//! The extent of a node is taken to run up to the start of the next node, as in v2.

use std::collections::HashMap;

use jactionlint_core::TextEdit;
use jactionlint_yaml::{Document, Kind, Node, NodeRef, Style, YamlError};
use sha2::{Digest, Sha256};

/// The text of a YAML error as the fixes print it (the port's form of a yaml.v4 error, as for config files).
pub fn yaml_error_text(e: &YamlError) -> String {
    if e.line == 0 {
        format!("go-yaml load error in reader at <unknown position>: {}", e.message)
    } else {
        format!("go-yaml load error at L{}.C{}: {}", e.line, e.column, e.message)
    }
}

/// `parseYAMLDocs`: every document of the source, with the aliases as nodes.
pub fn parse_yaml_docs(src: &[u8]) -> Result<Vec<Document>, YamlError> {
    let text = jactionlint_yaml::decode(src)?;
    jactionlint_yaml::load_all_raw(&text)
}

/// `yaml.Unmarshal` into a `yaml.Node`: the first document, with the aliases as nodes.
pub fn parse_yaml_first(src: &[u8]) -> Result<Document, YamlError> {
    let text = jactionlint_yaml::decode(src)?;
    jactionlint_yaml::load_raw(&text)
}

/// The key of a node in the maps of a [`NodeTable`]: its address. The trees which the tables are built from have no
/// shared nodes (aliases are nodes of their own).
pub type NodeId = *const Node;

pub fn id(n: &NodeRef) -> NodeId {
    std::rc::Rc::as_ptr(n)
}

/// `nodeTable`: the byte offsets of the nodes of parsed documents in the source.
pub struct NodeTable<'a> {
    src: &'a [u8],
    line_start: Vec<usize>,
    pub start: HashMap<NodeId, usize>,
    /// The offset where the subtree of the node ends: the start of the next node in document order which is not in
    /// the subtree, or the end of the source.
    pub end: HashMap<NodeId, usize>,
    pub in_flow: HashMap<NodeId, bool>,
}

impl<'a> NodeTable<'a> {
    /// `newNodeTable`. None when a node is at a position which is not in the source.
    pub fn new(src: &'a [u8], docs: &[Document]) -> Option<NodeTable<'a>> {
        let mut t =
            NodeTable { src, line_start: vec![0], start: HashMap::new(), end: HashMap::new(), in_flow: HashMap::new() };
        let mut i = 0;
        while i < src.len() {
            match src[i] {
                b'\n' => t.line_start.push(i + 1),
                b'\r' => {
                    if i + 1 < src.len() && src[i + 1] == b'\n' {
                        i += 1;
                    }
                    t.line_start.push(i + 1);
                }
                _ => {}
            }
            i += 1;
        }
        let mut order: Vec<NodeId> = Vec::new();
        // The index in order after the last node of the subtree
        let mut sub_end: HashMap<NodeId, usize> = HashMap::new();
        fn walk(
            t: &mut NodeTable,
            n: &NodeRef,
            flow: bool,
            order: &mut Vec<NodeId>,
            sub_end: &mut HashMap<NodeId, usize>,
        ) -> bool {
            if n.kind != Kind::Document {
                let Some(off) = t.offset(n.line, n.column) else { return false };
                t.start.insert(id(n), off);
                t.in_flow.insert(id(n), flow);
                order.push(id(n));
            }
            if n.kind == Kind::Alias {
                sub_end.insert(id(n), order.len());
                return true;
            }
            let f = flow || n.style == Style::Flow;
            for c in &n.content {
                if !walk(t, c, f, order, sub_end) {
                    return false;
                }
            }
            sub_end.insert(id(n), order.len());
            true
        }
        for d in docs {
            if !walk(&mut t, &d.root, false, &mut order, &mut sub_end) {
                return None;
            }
        }
        fn fill(t: &mut NodeTable, n: &NodeRef, order: &[NodeId], sub_end: &HashMap<NodeId, usize>) {
            if n.kind != Kind::Document {
                let i = sub_end[&id(n)];
                let e = if i < order.len() { t.start[&order[i]].max(t.start[&id(n)]) } else { t.src.len() };
                t.end.insert(id(n), e);
            }
            if n.kind == Kind::Alias {
                return;
            }
            for c in &n.content {
                fill(t, c, order, sub_end);
            }
        }
        for d in docs {
            fill(&mut t, &d.root, &order, &sub_end);
        }
        Some(t)
    }

    /// `offset`: a 1-based line and a 1-based column in code points as a byte offset.
    pub fn offset(&self, line: usize, col: usize) -> Option<usize> {
        if line < 1 || line > self.line_start.len() || col < 1 {
            return None;
        }
        let mut off = self.line_start[line - 1];
        for _ in 1..col {
            if off >= self.src.len() || self.src[off] == b'\n' || self.src[off] == b'\r' {
                return None;
            }
            off += utf8_width(&self.src[off..]);
        }
        Some(off)
    }

    /// `extent`: the offsets from the start of the first node to the end of the subtree of the last.
    pub fn extent(&self, first: NodeId, last: NodeId) -> (usize, usize) {
        (self.start[&first], self.end[&last])
    }
}

/// The width of the first character as `utf8.DecodeRune` reads it: 1 for a byte which does not start a valid
/// sequence.
pub fn utf8_width(b: &[u8]) -> usize {
    let n = match b.first() {
        None => return 0,
        Some(&c) if c < 0x80 => return 1,
        Some(&c) if c & 0xe0 == 0xc0 => 2,
        Some(&c) if c & 0xf0 == 0xe0 => 3,
        Some(&c) if c & 0xf8 == 0xf0 => 4,
        _ => return 1,
    };
    if b.len() >= n && std::str::from_utf8(&b[..n]).is_ok() { n } else { 1 }
}

/// `eachScalar`: the scalar nodes of the tree in document order.
pub fn each_scalar(n: &NodeRef, f: &mut dyn FnMut(&NodeRef)) {
    if n.kind == Kind::Scalar {
        f(n);
    }
    if n.kind == Kind::Alias {
        return;
    }
    for c in &n.content {
        each_scalar(c, f);
    }
}

/// `treeDiff`: one difference between the old and the new tree: a range of nodes of the old tree (none when the
/// difference is an addition) and the same for the new tree.
struct TreeDiff {
    path: String,
    old: Option<(NodeRef, NodeRef)>,
    new: Option<(NodeRef, NodeRef)>,
}

type Hash = [u8; 32];

#[derive(Default)]
struct Differ {
    hashes: HashMap<NodeId, Hash>,
    diffs: Vec<TreeDiff>,
}

impl Differ {
    fn hash(&mut self, n: &NodeRef) -> Hash {
        if let Some(h) = self.hashes.get(&id(n)) {
            return *h;
        }
        let mut b: Vec<u8> = Vec::new();
        match n.kind {
            Kind::Scalar => {
                b.push(b's');
                // `ShortTag`: a scalar with the non-specific tag `!`, which the node keeps as written, is a string
                let tag = if n.tag == "!" { "!!str" } else { n.tag.as_str() };
                b.extend_from_slice(tag.as_bytes());
                b.push(0);
                b.extend_from_slice(n.value.as_bytes());
            }
            Kind::Alias => {
                b.push(b'a');
                b.extend_from_slice(n.value.as_bytes());
            }
            Kind::Sequence => {
                b.push(b'q');
                for c in &n.content {
                    b.extend_from_slice(&self.hash(c));
                    b.push(1);
                }
            }
            Kind::Mapping => {
                b.push(b'm');
                let mut entries: Vec<Vec<u8>> = Vec::new();
                for kv in n.content.as_chunks::<2>().0 {
                    let mut e = self.hash(&kv[0]).to_vec();
                    e.push(2);
                    e.extend_from_slice(&self.hash(&kv[1]));
                    entries.push(e);
                }
                entries.sort();
                for e in entries {
                    b.extend_from_slice(&e);
                    b.push(1);
                }
            }
            Kind::Document => {
                b.push(b'd');
                for c in &n.content {
                    b.extend_from_slice(&self.hash(c));
                }
            }
        }
        let h: Hash = Sha256::digest(&b).into();
        self.hashes.insert(id(n), h);
        h
    }

    fn add(&mut self, path: String, old: Option<(NodeRef, NodeRef)>, new: Option<(NodeRef, NodeRef)>) {
        self.diffs.push(TreeDiff { path, old, new });
    }

    /// `compare`: the differences between two nodes at the same place.
    fn compare(&mut self, path: &str, a: &NodeRef, b: &NodeRef) {
        if self.hash(a) == self.hash(b) {
            return;
        }
        if a.kind != b.kind {
            self.add(path.to_string(), Some((a.clone(), a.clone())), Some((b.clone(), b.clone())));
            return;
        }
        match a.kind {
            Kind::Document if a.content.len() == 1 && b.content.len() == 1 => {
                return self.compare(path, &a.content[0], &b.content[0]);
            }
            Kind::Mapping => return self.compare_mappings(path, a, b),
            Kind::Sequence => return self.compare_sequences(path, a, b),
            _ => {}
        }
        self.add(path.to_string(), Some((a.clone(), a.clone())), Some((b.clone(), b.clone())));
    }

    fn compare_mappings(&mut self, path: &str, a: &NodeRef, b: &NodeRef) {
        type Entry = (NodeRef, NodeRef);
        type Index = (HashMap<(Hash, usize), Entry>, Vec<(Hash, usize)>);
        let mut index = |n: &NodeRef| -> Index {
            let mut m = HashMap::new();
            let mut order = Vec::new();
            let mut seen: HashMap<Hash, usize> = HashMap::new();
            for kv in n.content.as_chunks::<2>().0 {
                let k = self.hash(&kv[0]);
                let c = seen.entry(k).or_insert(0);
                *c += 1;
                let id = (k, *c);
                m.insert(id, (kv[0].clone(), kv[1].clone()));
                order.push(id);
            }
            (m, order)
        };
        let (am, aorder) = index(a);
        let (bm, border) = index(b);
        for id in &aorder {
            let ae = &am[id];
            let sub = format!("{path}.{}", key_text(&ae.0));
            match bm.get(id) {
                None => self.add(sub, Some((ae.0.clone(), ae.1.clone())), None),
                Some(be) => self.compare(&sub, &ae.1, &be.1),
            }
        }
        for id in &border {
            if !am.contains_key(id) {
                let be = &bm[id];
                self.add(format!("{path}.{}", key_text(&be.0)), None, Some((be.0.clone(), be.1.clone())));
            }
        }
    }

    fn compare_sequences(&mut self, path: &str, a: &NodeRef, b: &NodeRef) {
        let (ac, bc) = (&a.content, &b.content);
        let mut pre = 0;
        while pre < ac.len() && pre < bc.len() && self.hash(&ac[pre]) == self.hash(&bc[pre]) {
            pre += 1;
        }
        let mut suf = 0;
        while suf < ac.len() - pre
            && suf < bc.len() - pre
            && self.hash(&ac[ac.len() - 1 - suf]) == self.hash(&bc[bc.len() - 1 - suf])
        {
            suf += 1;
        }
        let am = &ac[pre..ac.len() - suf];
        let bm = &bc[pre..bc.len() - suf];
        let (n, m) = (am.len(), bm.len());
        // The gaps between the items which the longest common subsequence of the middle matches
        let mut gaps: Vec<(Vec<usize>, Vec<usize>)> = Vec::new();
        if n * m > 4_000_000 {
            gaps.push(((0..n).collect(), (0..m).collect()));
        } else {
            let ah: Vec<Hash> = am.iter().map(|x| self.hash(x)).collect();
            let bh: Vec<Hash> = bm.iter().map(|x| self.hash(x)).collect();
            let mut l = vec![vec![0usize; m + 1]; n + 1];
            for i in (0..n).rev() {
                for j in (0..m).rev() {
                    l[i][j] = if ah[i] == bh[j] { l[i + 1][j + 1] + 1 } else { l[i + 1][j].max(l[i][j + 1]) };
                }
            }
            let (mut i, mut j) = (0, 0);
            let mut cur: (Vec<usize>, Vec<usize>) = (Vec::new(), Vec::new());
            while i < n || j < m {
                if i < n && j < m && ah[i] == bh[j] {
                    if !cur.0.is_empty() || !cur.1.is_empty() {
                        gaps.push(std::mem::take(&mut cur));
                    }
                    i += 1;
                    j += 1;
                } else if j >= m || (i < n && l[i + 1][j] >= l[i][j + 1]) {
                    cur.0.push(i);
                    i += 1;
                } else {
                    cur.1.push(j);
                    j += 1;
                }
            }
            if !cur.0.is_empty() || !cur.1.is_empty() {
                gaps.push(cur);
            }
        }
        for (ga, gb) in gaps {
            let k = ga.len().min(gb.len());
            for x in 0..k {
                let (ia, ib) = (ga[x], gb[x]);
                self.compare(&format!("{path}[{}]", pre + ia), &am[ia], &bm[ib]);
            }
            for &ia in &ga[k..] {
                self.add(format!("{path}[{}]", pre + ia), Some((am[ia].clone(), am[ia].clone())), None);
            }
            for &ib in &gb[k..] {
                self.add(format!("{path}[{}]", pre + ib), None, Some((bm[ib].clone(), bm[ib].clone())));
            }
        }
    }
}

fn key_text(k: &Node) -> &str {
    if k.kind == Kind::Scalar { &k.value } else { "?" }
}

/// `verifyFix`: checks the source produced by applying the edits to the old source. See the documentation of the
/// module for what is checked. The error is the reason, as v2 words it.
pub fn verify_fix(old_src: &[u8], new_src: &[u8], edits: &[TextEdit]) -> Result<(), String> {
    if std::str::from_utf8(new_src).is_err() {
        return Err("the result is not valid UTF-8".to_string());
    }
    let new_docs = parse_yaml_docs(new_src)
        .map_err(|e| format!("the result is not valid YAML: {}", yaml_error_text(&e).replace('\n', " ")))?;
    let old_docs = parse_yaml_docs(old_src)
        .map_err(|e| format!("the original is not valid YAML: {}", yaml_error_text(&e).replace('\n', " ")))?;
    if old_docs.len() != new_docs.len() {
        return Err(format!("the number of YAML documents changed from {} to {}", old_docs.len(), new_docs.len()));
    }
    let (Some(old_t), Some(new_t)) = (NodeTable::new(old_src, &old_docs), NodeTable::new(new_src, &new_docs)) else {
        return Err("cannot map the YAML nodes to the source".to_string());
    };

    // The ranges of the edits in the old and the new source
    let mut sorted: Vec<&TextEdit> = edits.iter().collect();
    sorted.sort_by_key(|e| (e.start, e.end));
    let mut spans: Vec<(usize, usize, usize, usize)> = Vec::with_capacity(sorted.len());
    let mut delta: isize = 0;
    for e in sorted {
        let ns = (e.start as isize + delta) as usize;
        spans.push((e.start, e.end, ns, ns + e.new_text.len()));
        delta += e.new_text.len() as isize - (e.end as isize - e.start as isize);
    }
    let touches = |s: usize, e: usize, lo: usize, hi: usize| lo < e && s <= hi;

    let mut d = Differ::default();
    for (i, (o, n)) in old_docs.iter().zip(&new_docs).enumerate() {
        d.compare(&format!("document {}", i + 1), &o.root, &n.root);
    }
    for df in &d.diffs {
        let mut claimed = false;
        if let Some((f, l)) = &df.old {
            let (s, e) = old_t.extent(id(f), id(l));
            claimed = spans.iter().any(|sp| touches(s, e, sp.0, sp.1));
        }
        if !claimed && let Some((f, l)) = &df.new {
            let (s, e) = new_t.extent(id(f), id(l));
            claimed = spans.iter().any(|sp| touches(s, e, sp.2, sp.3));
        }
        if !claimed {
            let line = df.old.as_ref().or(df.new.as_ref()).map_or(0, |(f, _)| f.line);
            return Err(format!(
                "the result differs from the original at {} (line {line}), away from the edits",
                df.path.strip_prefix("document 1").unwrap_or(&df.path)
            ));
        }
    }
    Ok(())
}

#[cfg(test)]
mod tests;
