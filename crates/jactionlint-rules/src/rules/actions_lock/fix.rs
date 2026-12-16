//! The port of actions_lock_fix.go: the fixes of the rule "actions-lock" delete the entries of the lock file which
//! nothing uses: a workflow which does not exist any more, a pin which a workflow does not use any more, and a
//! dependency which no workflow reaches. A fix which deletes a workflow or a pin deletes with it the dependencies which
//! only that entry reached, as `gh actions-lock` prunes them. Nothing else is written: an entry which is missing is
//! resolved on GitHub, with the actions which a composite action runs, which is what `gh actions-lock` is for.
//!
//! Every edit deletes whole lines, so the rest of the file stays byte for byte the same. A collection which loses all
//! its entries is written empty ("[]" or "{}"), as gh actions-lock writes it. An entry which is not written in the
//! block style that gh actions-lock writes (a flow mapping or list, an entry which shares its line) has no fix. The
//! fixes are only offered for a lock file whose version is known (see `ActionsLock::usable`), as the checks which
//! report the entries are.
//!
//! The findings get their fixes once the ignores have dropped what they drop ([`LockPrunes::attach`], which the
//! linter calls after `finishCheck`): a fix must not delete an entry whose finding was ignored.

use std::collections::{BTreeMap, HashMap, HashSet};
use std::sync::LazyLock;

use jactionlint_core::{Error, Fix, NoFix, NoFixCode, TextEdit};
use jactionlint_dependabot::actions_lock::{ActionsLock, LockEntry, LockNode, parse_lock_pin};
use jactionlint_fix::engine::apply_edits;
use jactionlint_yaml::Kind;
use regex::Regex;

use super::ID;

/// `lockNoFixShape`: the reason an entry which the edits cannot delete exactly has no fix.
pub fn lock_no_fix_shape() -> NoFix {
    NoFix {
        code: NoFixCode::UnsupportedShape,
        reason: "the entry is not written in the block style of gh actions-lock, so the fix cannot delete it exactly: remove it by hand or run `gh actions-lock`".to_string(),
        option: String::new(),
    }
}

/// `reLockKeyLine`: a line which has only a key of a block mapping and its colon, and maybe a comment: its value is
/// on the lines below. The first group ends at the colon, the second is the comment and the space before it. `\s` of
/// Go is ASCII.
static RE_LOCK_KEY_LINE: LazyLock<Regex> = LazyLock::new(|| {
    Regex::new(r##"^([ ]*(?:'(?:[^']|'')*'|"(?:[^"\\]|\\.)*"|[^'"#\t\n\x0C\r ][^#]*?)[ ]*:)([ ]+#.*)?[ ]*$"##).unwrap()
});

/// `reLockSeqItem`: a line which starts an item of a block sequence. In a block mapping such a line at the indentation
/// of a key is an item of the value of the key before it, which YAML allows ("key:\n- item").
fn is_seq_item(body: &str) -> bool {
    body == "-" || body.starts_with("- ")
}

/// `reLockItemPrefix` (`^[ ]*-[ ]+$`): the text before the value of an item of a block sequence.
fn is_item_prefix(s: &str) -> bool {
    let t = s.trim_start_matches(' ');
    t.len() >= 2 && t.starts_with('-') && t[1..].bytes().all(|b| b == b' ')
}

/// `columnInLine`: the byte offset of the 1-based column of a line, counted in code points. `None` when the line is
/// too short for the column; the column just after the last character is valid.
fn column_in_line(line: &str, col: usize) -> Option<usize> {
    if col < 1 {
        return None;
    }
    let mut n = 1;
    for (i, _) in line.char_indices() {
        if n == col {
            return Some(i);
        }
        n += 1;
    }
    (n == col).then_some(line.len())
}

/// `lockEditor`: builds the edits which delete entries of a lock file.
struct LockEditor<'a> {
    src: &'a str,
    /// The byte offset where each line starts; the text after a trailing line break is a line.
    starts: Vec<usize>,
}

/// `lockBlock`: the lines of an entry, `[first, last]`.
#[derive(Clone, Copy)]
struct LockBlock {
    first: usize,
    last: usize,
}

/// `lockCollection`: a mapping or a list of the lock file which entries are deleted from.
struct LockCollection<'a> {
    /// The position of the key whose value it is, for "[]" and "{}".
    key: Option<(usize, usize)>,
    node: Option<&'a LockNode>,
    /// What an empty one is written as.
    empty: &'static str,
}

impl<'a> LockEditor<'a> {
    fn new(src: &'a str) -> LockEditor<'a> {
        let mut starts = vec![0];
        starts.extend(src.bytes().enumerate().filter(|(_, b)| *b == b'\n').map(|(i, _)| i + 1));
        LockEditor { src, starts }
    }

    /// `lineIndex.startOf`: the byte offset of the first byte of the 1-based line.
    fn start_of(&self, line: usize) -> Option<usize> {
        if line < 1 || line > self.starts.len() {
            return None;
        }
        Some(self.starts[line - 1])
    }

    /// `line`: the text of the 1-based line without its line break.
    fn line(&self, n: usize) -> &'a str {
        let Some(s) = self.start_of(n) else { return "" };
        let mut t = &self.src[s..];
        if let Some(i) = t.find('\n') {
            t = &t[..i];
        }
        t.strip_suffix('\r').unwrap_or(t)
    }

    /// `lineEnd`: the offset just after the line break of the 1-based line, or the end of the source.
    fn line_end(&self, n: usize) -> usize {
        self.start_of(n + 1).unwrap_or(self.src.len())
    }

    /// `contentEnd`: the offset of the line break which ends the 1-based line, or the end of the source.
    fn content_end(&self, n: usize) -> usize {
        self.start_of(n).unwrap_or(0) + self.line(n).len()
    }

    /// `block`: the lines of the entry whose key (or item) starts at the 1-based line and column. The text before the
    /// column must be the indentation of a block mapping, or of a block sequence and its "-" when `item` is set. The
    /// entry goes on as long as the lines are indented deeper than it starts. Blank lines and comments at its end
    /// belong to what follows.
    fn block(&self, line: usize, col: usize, item: bool) -> Option<LockBlock> {
        let text = self.line(line);
        let pre = column_in_line(text, col)?;
        let mut indent = pre;
        if item {
            if !is_item_prefix(&text[..pre]) {
                return None;
            }
            indent = text.find('-').unwrap_or(0);
        } else if !text[..pre].trim_start_matches(' ').is_empty() {
            return None;
        }
        let mut b = LockBlock { first: line, last: line };
        let mut n = line + 1;
        while let Some(s) = self.start_of(n)
            && s < self.src.len()
        {
            let t = self.line(n);
            let body = t.trim_start_matches(' ');
            if !(body.is_empty() || body.starts_with('#')) {
                let d = t.len() - body.len();
                if d < indent || d == indent && (item || !is_seq_item(body)) {
                    break;
                }
                b.last = n;
            }
            n += 1;
        }
        Some(b)
    }

    /// `delete`: the edits which delete the entries of the collection which start at the positions. `None` when one of
    /// them cannot be deleted exactly.
    fn delete(&self, c: &LockCollection<'_>, starts: &[(usize, usize)]) -> Option<Vec<TextEdit>> {
        let node = c.node?;
        if node.flow || (node.kind != Kind::Mapping && node.kind != Kind::Sequence) {
            return None;
        }
        let item = node.kind == Kind::Sequence;
        let mut blocks = Vec::with_capacity(starts.len());
        let mut seen = HashSet::new();
        for &(line, col) in starts {
            if !seen.insert(line) {
                continue;
            }
            blocks.push(self.block(line, col, item)?);
        }
        if blocks.is_empty() {
            return None;
        }
        if blocks.len() == node.size()
            && let Some(key) = c.key
        {
            // Nothing is left: the value is written empty after the colon of the key
            return self.empty(key, c.empty, &blocks);
        }
        let mut edits = Vec::with_capacity(blocks.len());
        for b in &blocks {
            edits.push(TextEdit {
                start: self.start_of(b.first).unwrap_or(0),
                end: self.line_end(b.last),
                new_text: String::new(),
            });
        }
        Some(edits)
    }

    /// `empty`: the edit which deletes all the entries of the collection, its blocks, and writes the value empty after
    /// the colon of its key. The comment of the key line is kept, and so are the comment lines between the entries,
    /// which do not belong to one of them: they follow the key line as they were. `None` when the key does not have
    /// its own line or the entries do not follow it.
    fn empty(&self, key: (usize, usize), empty: &str, blocks: &[LockBlock]) -> Option<Vec<TextEdit>> {
        let key_line = key.0;
        let m = RE_LOCK_KEY_LINE.captures(self.line(key_line))?;
        let (mut first, mut last) = (blocks[0].first, blocks[0].last);
        for b in blocks {
            first = first.min(b.first);
            last = last.max(b.last);
        }
        if first <= key_line {
            return None;
        }
        let eol =
            if self.src[self.content_end(key_line)..self.line_end(key_line)].ends_with("\r\n") { "\r\n" } else { "\n" };
        let mut text = format!(" {empty}{}", m.get(2).map_or("", |c| c.as_str()).trim_end_matches(' '));
        for n in key_line + 1..=last {
            let in_block = blocks.iter().any(|b| b.first <= n && n <= b.last);
            let t = self.line(n);
            if !in_block && t.trim_start_matches(' ').starts_with('#') {
                text.push_str(eol);
                text.push_str(t);
            }
        }
        let start = self.start_of(key_line).unwrap_or(0) + m[1].len();
        Some(vec![TextEdit { start, end: self.content_end(last), new_text: text }])
    }
}

/// `lockPrune`: a finding of an entry which nothing uses, and the entry: a workflow, a pin of a workflow or a
/// dependency. The finding is found again among those the linter keeps by its position and its message.
#[derive(Debug, Clone)]
pub(super) struct LockPrune {
    pub line: usize,
    pub col: usize,
    pub message: String,
    pub desc: String,
    /// The indices of the workflows in `ActionsLock::workflows`.
    pub workflows: Vec<usize>,
    /// The pins: the index of the workflow and the index of the pin in it.
    pub pins: Vec<(usize, usize)>,
    /// The canonical keys of the dependencies.
    pub deps: Vec<String>,
}

/// `lockPlan`: what one fix deletes: the entries of its findings, and the dependencies which nothing reaches without
/// them.
#[derive(Default)]
struct LockPlan {
    workflows: HashSet<usize>,
    pins: HashMap<usize, HashSet<usize>>,
    deps: HashSet<String>,
}

impl LockPlan {
    fn pin(&self, w: usize, i: usize) -> bool {
        self.pins.get(&w).is_some_and(|s| s.contains(&i))
    }
}

/// The findings of the entries of a lock file which nothing uses, which get their fixes after the ignores (the
/// `prunes` of `lockFileChecks`).
pub struct LockPrunes {
    lock: ActionsLock,
    src: Vec<u8>,
    pub(super) prunes: Vec<LockPrune>,
    /// False when what a workflow which stays uses was not read: a fix then keeps the dependencies, which that
    /// workflow may use (`!unknownUsage`).
    orphans: bool,
}

impl LockPrunes {
    pub(super) fn new(lock: ActionsLock, src: &[u8], prunes: Vec<LockPrune>, orphans: bool) -> LockPrunes {
        LockPrunes { lock, src: src.to_vec(), prunes, orphans }
    }

    /// Whether there is no finding to fix.
    pub fn is_empty(&self) -> bool {
        self.prunes.is_empty()
    }

    /// The `attachPruneFixes` of `checkActionsLock`: `out` are the findings which the linter keeps after the ignores
    /// (`finishCheck`). A prune whose finding is not among them was dropped by an ignore, and its entry stays.
    pub fn attach(&self, out: &mut [Error]) {
        let mut fixed: Vec<(&LockPrune, usize)> = Vec::new();
        let mut dropped: Vec<&LockPrune> = Vec::new();
        for p in &self.prunes {
            let found =
                out.iter().position(|e| e.id == ID && e.line == p.line && e.column == p.col && e.message == p.message);
            match found {
                Some(i) => fixed.push((p, i)),
                None => dropped.push(p),
            }
        }
        let Ok(text) = std::str::from_utf8(&self.src) else {
            // Not text: no edit can be checked (the YAML parser rejects such a file, which has no such finding)
            for (_, i) in fixed {
                out[i].no_fix = Some(lock_no_fix_shape());
            }
            return;
        };
        self.attach_prune_fixes(&LockEditor::new(text), &fixed, &dropped, out);
    }

    /// `attachPruneFixes`: gives the findings of the entries which nothing uses their fixes. Each finding has the fix
    /// which deletes its entry, so that a tool which applies some of the fixes of a SARIF log gets a valid file, but
    /// the fixes which together delete every entry of a collection are one: it is written empty ("[]" or "{}") rather
    /// than left without a value. That fix is attached to the first of its findings, and the others say so.
    ///
    /// `dropped` are the prunes whose findings an ignore dropped: their entries stay. A finding which the baseline
    /// accepts is not dropped, and its fix applies, as for the other rules.
    fn attach_prune_fixes(
        &self,
        e: &LockEditor<'_>,
        prunes: &[(&LockPrune, usize)],
        dropped: &[&LockPrune],
        out: &mut [Error],
    ) {
        if prunes.is_empty() {
            return;
        }
        let keep_deps: HashSet<String> = dropped.iter().flat_map(|p| p.deps.iter().cloned()).collect();
        let plan = |ps: &[usize]| {
            let ps: Vec<&LockPrune> = ps.iter().map(|&i| prunes[i].0).collect();
            self.plan(&ps, &keep_deps)
        };
        let mut group: Vec<usize> = (0..prunes.len()).collect();
        fn root(group: &[usize], mut i: usize) -> usize {
            while group[i] != i {
                i = group[i];
            }
            i
        }
        let members = |group: &[usize]| {
            let mut m: BTreeMap<usize, Vec<usize>> = BTreeMap::new();
            for i in 0..prunes.len() {
                m.entry(root(group, i)).or_default().push(i);
            }
            m
        };
        // Merge the groups whose fixes together delete every entry of a collection, until no other collection is
        // emptied
        for _ in 0..prunes.len() {
            let mut deleted: HashMap<String, HashSet<usize>> = HashMap::new();
            let mut touch: BTreeMap<String, Vec<usize>> = BTreeMap::new();
            for (r, ps) in members(&group) {
                for (c, lines) in self.entries(&plan(&ps)) {
                    deleted.entry(c.clone()).or_default().extend(lines);
                    touch.entry(c).or_default().push(r);
                }
            }
            let mut merged = false;
            for (c, rs) in &touch {
                if rs.len() < 2 || deleted[c].len() as isize != self.size(c) {
                    continue;
                }
                for &r in &rs[1..] {
                    let (a, b) = (root(&group, rs[0]), root(&group, r));
                    if a != b {
                        group[a.max(b)] = a.min(b);
                        merged = true;
                    }
                }
            }
            if !merged {
                break;
            }
        }
        for (_, mut ps) in members(&group) {
            ps.sort_by(|&a, &b| jactionlint_core::error::compare(&out[prunes[a].1], &out[prunes[b].1]));
            let fix = self.plan_fix(e, &plan(&ps)).map(|mut f| {
                f.description = if ps.len() > 1 {
                    "Remove the entries of the lock file which nothing uses".to_string()
                } else {
                    prunes[ps[0]].0.desc.clone()
                };
                f
            });
            let first_line = out[prunes[ps[0]].1].line;
            for (i, &p) in ps.iter().enumerate() {
                let err = &mut out[prunes[p].1];
                match &fix {
                    Err(why) => err.no_fix = Some(why.clone()),
                    Ok(f) if i == 0 => err.fix = Some(f.clone()),
                    Ok(_) => {
                        err.no_fix = Some(NoFix {
                            code: NoFixCode::EditConflict,
                            reason: format!(
                                "the fix of the finding at line {first_line} removes this entry too: together the entries are all of their list or mapping, which the fix writes empty"
                            ),
                            option: String::new(),
                        })
                    }
                }
            }
        }
    }

    /// The collection "workflows" of the lock file.
    fn workflows_collection(&self) -> LockCollection<'_> {
        LockCollection { key: self.lock.workflows_key, node: self.lock.workflows_node.as_ref(), empty: "{}" }
    }

    fn deps_collection(&self) -> LockCollection<'_> {
        LockCollection { key: self.lock.deps_key, node: self.lock.deps_node.as_ref(), empty: "{}" }
    }

    fn pins_collection(&self, w: usize) -> LockCollection<'_> {
        let w = &self.lock.workflows[w];
        LockCollection { key: Some((w.line, w.col)), node: w.value.as_ref(), empty: "[]" }
    }

    /// `depKeyNodes`: the keys of "dependencies" whose canonical key is one of the keys: every spelling of them, with
    /// their index among the keys.
    fn dep_key_nodes(&self, keys: &HashSet<String>) -> Vec<(usize, &LockEntry)> {
        let Some(n) = self.lock.deps_node.as_ref().filter(|n| n.kind == Kind::Mapping) else { return Vec::new() };
        n.entries
            .iter()
            .enumerate()
            .filter(|(_, k)| {
                let (p, ok) = parse_lock_pin(&k.value, k.line, k.column);
                ok && keys.contains(&p.key)
            })
            .collect()
    }

    /// `reached`: the dependencies which the pins of the workflows reach, directly or through the "uses" of other
    /// dependencies. `skip` tells which pins are left out.
    fn reached(&self, skip: impl Fn(usize, usize) -> bool) -> HashSet<String> {
        // with a work list rather than recursion, so that a long chain of dependencies cannot overflow the stack
        fn reach(lock: &ActionsLock, key: &str, reached: &mut HashSet<String>) {
            let mut todo = vec![key.to_string()];
            while let Some(key) = todo.pop() {
                if !reached.insert(key.clone()) {
                    continue;
                }
                if let Some(d) = lock.dependency(&key) {
                    todo.extend(d.uses.iter().map(|u| u.key.clone()));
                }
            }
        }
        let mut reached = HashSet::new();
        for (wi, w) in self.lock.workflows.iter().enumerate() {
            for (i, p) in w.pins.iter().enumerate() {
                if !skip(wi, i) {
                    reach(&self.lock, &p.key, &mut reached);
                }
            }
        }
        reached
    }

    /// `orphans`: the dependencies which the pins reach and which nothing reaches when the pins which `skip` tells are
    /// deleted.
    fn orphans(&self, skip: impl Fn(usize, usize) -> bool) -> HashSet<String> {
        let before = self.reached(|_, _| false);
        let after = self.reached(skip);
        before.into_iter().filter(|k| !after.contains(k) && self.lock.dependency(k).is_some()).collect()
    }

    /// `plan`: what the fix of the prunes deletes. The dependencies which `keep` lists stay, with all they use: their
    /// findings were dropped by an ignore. Without `orphans` (what a workflow which stays uses is not known) the
    /// dependencies which only the deleted entries reach stay, since that workflow may use them.
    fn plan(&self, ps: &[&LockPrune], keep: &HashSet<String>) -> LockPlan {
        let mut p = LockPlan::default();
        for x in ps {
            p.workflows.extend(x.workflows.iter().copied());
            for &(w, i) in &x.pins {
                p.pins.entry(w).or_default().insert(i);
            }
            p.deps.extend(x.deps.iter().cloned());
        }
        if self.orphans {
            let gone = self.orphans(|w, i| p.workflows.contains(&w) || p.pin(w, i));
            p.deps.extend(gone);
        }
        // What `keep` reaches stays, with a work list as in `reached`
        let mut seen = HashSet::new();
        let mut todo: Vec<String> = keep.iter().cloned().collect();
        while let Some(k) = todo.pop() {
            if !seen.insert(k.clone()) {
                continue;
            }
            p.deps.remove(&k);
            if let Some(d) = self.lock.dependency(&k) {
                todo.extend(d.uses.iter().map(|u| u.key.clone()));
            }
        }
        p
    }

    /// `entries`: the entries which the plan deletes by collection: "W" for "workflows", "D" for "dependencies" and
    /// "P" and the path of a workflow for its pins. An entry is the line where it starts.
    fn entries(&self, p: &LockPlan) -> HashMap<String, HashSet<usize>> {
        let mut out: HashMap<String, HashSet<usize>> = HashMap::new();
        for &w in &p.workflows {
            out.entry("W".to_string()).or_default().insert(self.lock.workflows[w].line);
        }
        for (&w, items) in &p.pins {
            if p.workflows.contains(&w) {
                continue;
            }
            let wf = &self.lock.workflows[w];
            for &i in items {
                out.entry(format!("P{}", wf.key)).or_default().insert(wf.pins[i].line);
            }
        }
        for (_, k) in self.dep_key_nodes(&p.deps) {
            out.entry("D".to_string()).or_default().insert(k.line);
        }
        out
    }

    /// `size`: the number of entries of the collection which `entries` names, -1 when there is none.
    fn size(&self, c: &str) -> isize {
        match c {
            "W" if self.lock.workflows_node.is_some() => {
                self.lock.workflows_node.as_ref().map_or(-1, |n| n.size() as isize)
            }
            "D" if self.lock.deps_node.is_some() => self.lock.deps_node.as_ref().map_or(-1, |n| n.size() as isize),
            _ => match c.strip_prefix('P').and_then(|k| self.lock.workflow(k)).and_then(|w| w.value.as_ref()) {
                Some(n) => n.size() as isize,
                None => -1,
            },
        }
    }

    /// `planFix`: the fix which deletes what the plan says.
    fn plan_fix(&self, e: &LockEditor<'_>, p: &LockPlan) -> Result<Fix, NoFix> {
        let mut edits = Vec::new();
        let mut add = |c: LockCollection<'_>, starts: &[(usize, usize)]| {
            if starts.is_empty() {
                return true;
            }
            match e.delete(&c, starts) {
                Some(more) => {
                    edits.extend(more);
                    true
                }
                None => false,
            }
        };
        let gone: Vec<(usize, usize)> = (self.lock.workflows.iter().enumerate())
            .filter(|(wi, _)| p.workflows.contains(wi))
            .map(|(_, w)| (w.line, w.col))
            .collect();
        if !add(self.workflows_collection(), &gone) {
            return Err(lock_no_fix_shape());
        }
        for (wi, w) in self.lock.workflows.iter().enumerate() {
            if p.workflows.contains(&wi) || p.pins.get(&wi).is_none_or(|s| s.is_empty()) {
                continue;
            }
            let items: Vec<(usize, usize)> =
                w.pins.iter().enumerate().filter(|(i, _)| p.pin(wi, *i)).map(|(_, pin)| (pin.line, pin.col)).collect();
            if !add(self.pins_collection(wi), &items) {
                return Err(lock_no_fix_shape());
            }
        }
        let deps: Vec<(usize, usize)> = self.dep_key_nodes(&p.deps).iter().map(|(_, k)| (k.line, k.column)).collect();
        if !add(self.deps_collection(), &deps) {
            return Err(lock_no_fix_shape());
        }
        if edits.is_empty() || !self.pruned_to(&apply_edits(e.src.as_bytes(), &edits), p) {
            return Err(lock_no_fix_shape());
        }
        Ok(Fix {
            description: "Remove the entries of the lock file which nothing uses".to_string(),
            unsafe_: false,
            edits,
        })
    }

    /// `prunedTo`: whether the source is the lock file without the entries which the plan deletes and with all the
    /// others, in their order, and still a lock file which is read. It guards the fix against a shape of the file
    /// which the line edits do not handle.
    fn pruned_to(&self, src: &[u8], p: &LockPlan) -> bool {
        let l = &self.lock;
        let n = ActionsLock::parse_content(&l.path, src);
        if !n.usable()
            || !same_kind(l.workflows_node.as_ref(), n.workflows_node.as_ref())
            || !same_kind(l.deps_node.as_ref(), n.deps_node.as_ref())
        {
            return false;
        }
        let want: Vec<&str> = (l.workflows.iter().enumerate())
            .filter(|(wi, _)| !p.workflows.contains(wi))
            .map(|(_, w)| w.key.as_str())
            .collect();
        let got: Vec<&str> = n.workflows.iter().map(|w| w.key.as_str()).collect();
        if want != got {
            return false;
        }
        for (wi, w) in l.workflows.iter().enumerate() {
            if p.workflows.contains(&wi) {
                continue;
            }
            let want: Vec<&str> =
                w.pins.iter().enumerate().filter(|(i, _)| !p.pin(wi, *i)).map(|(_, pin)| pin.raw.as_str()).collect();
            let Some(nw) = n.workflow(&w.key) else { return false };
            if !same_kind(w.value.as_ref(), nw.value.as_ref()) {
                return false;
            }
            let got: Vec<&str> = nw.pins.iter().map(|pin| pin.raw.as_str()).collect();
            if want != got {
                return false;
            }
        }
        let gone: HashSet<usize> = self.dep_key_nodes(&p.deps).into_iter().map(|(i, _)| i).collect();
        let want: Vec<&str> = l.deps_node.as_ref().map_or_else(Vec::new, |d| {
            d.entries.iter().enumerate().filter(|(i, _)| !gone.contains(i)).map(|(_, k)| k.value.as_str()).collect()
        });
        let got: Vec<&str> =
            n.deps_node.as_ref().map_or_else(Vec::new, |d| d.entries.iter().map(|k| k.value.as_str()).collect());
        want == got
    }
}

/// `lockSameKind`: whether a collection of the lock file is of the same kind after the fix as before it: a mapping
/// or a list which lost all its entries must not be left as null.
fn same_kind(before: Option<&LockNode>, after: Option<&LockNode>) -> bool {
    match (before, after) {
        (None, None) => true,
        (Some(a), Some(b)) => a.kind == b.kind,
        _ => false,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn helpers() {
        assert!(is_item_prefix("  - ") && is_item_prefix("-   ") && !is_item_prefix("  -") && !is_item_prefix(" x- "));
        assert!(is_seq_item("-") && is_seq_item("- a") && !is_seq_item("-a"));
        assert_eq!(column_in_line("aé b", 3), Some(3));
        assert_eq!(column_in_line("ab", 3), Some(2));
        assert_eq!(column_in_line("ab", 4), None);
        let m = RE_LOCK_KEY_LINE.captures("workflows: # one   ").unwrap();
        assert_eq!((&m[1], &m[2]), ("workflows:", " # one   "));
        let m = RE_LOCK_KEY_LINE.captures("    '.github/workflows/a.yml':").unwrap();
        assert!(m.get(2).is_none());
        assert!(RE_LOCK_KEY_LINE.captures("workflows: {}").is_none());
    }
}
