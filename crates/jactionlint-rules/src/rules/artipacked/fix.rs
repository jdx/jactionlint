//! The fixes which add an input under the `with:` of an action step: `persist-credentials: false` of artipacked
//! (`attachFix`, `persistCredentialsEdit`, `persistFixesHold` of rule_artipacked.go) and the input of
//! fail-fast-action-inputs (`attachFix`, `withInputEdit`, `inputFixesHold`), with the YAML helpers they share
//! (`mappingEntry`, `indexStepMappings`, `followPath`, `persistCredentialsFlowEdit`).
//!
//! The edits are computed on the YAML tree of the file (`yaml.Unmarshal` into a `yaml.Node`), and checked together
//! when the workflow is done: the file must still be YAML with the input in the same step. A fix which does not hold
//! is dropped for the reason of the rule.

use std::collections::{HashMap, HashSet};

use jactionlint_core::{Fix, NoFix, NoFixCode, TextEdit};
use jactionlint_fix::engine::apply_edits;
use jactionlint_fix::verify::parse_yaml_first;
use jactionlint_workflow::ast::{ExecAction, Pos};
use jactionlint_yaml::{Document, Kind, NodeRef, Style};

use crate::rule::RuleBase;
use crate::support::source::SourceIndex;

/// `stepMapping`: a mapping node of the document with the path of child indexes from the document to it.
pub(crate) struct StepMapping {
    pub path: Vec<usize>,
    pub node: NodeRef,
}

/// The step mappings by the line and the column of their `uses` value.
pub(crate) type StepMappings = HashMap<(usize, usize), StepMapping>;

/// `mappingEntry`: the key and the value node of the key in a mapping node, `None` when the node is not a mapping or
/// has no such key.
pub(crate) fn mapping_entry<'a>(m: &'a NodeRef, key: &str) -> Option<(&'a NodeRef, &'a NodeRef)> {
    if m.kind != Kind::Mapping {
        return None;
    }
    m.content.as_chunks::<2>().0.iter().find(|[k, _]| k.value == key).map(|[k, v]| (k, v))
}

/// `indexStepMappings`: records the mapping nodes which have a `uses` key by the position of its value, with the path
/// of child indexes from the document to the node.
pub(crate) fn index_step_mappings(n: &NodeRef, path: &mut Vec<usize>, into: &mut StepMappings) {
    if let Some((_, v)) = mapping_entry(n, "uses") {
        into.entry((v.line, v.column)).or_insert_with(|| StepMapping { path: path.clone(), node: n.clone() });
    }
    for (i, c) in n.content.iter().enumerate() {
        path.push(i);
        index_step_mappings(c, path, into);
        path.pop();
    }
}

/// `followPath`.
pub(crate) fn follow_path(n: &NodeRef, path: &[usize]) -> Option<NodeRef> {
    let mut n = n.clone();
    for &i in path {
        n = n.content.get(i)?.clone();
    }
    Some(n)
}

/// The names of the anchors which an alias of the tree names.
pub(crate) fn aliased_anchors(n: &NodeRef, into: &mut HashSet<String>) {
    if n.kind == Kind::Alias {
        into.insert(n.value.clone());
        return;
    }
    for c in &n.content {
        aliased_anchors(c, into);
    }
}

/// Whether the fix of the step at `path` would edit a node which an alias repeats elsewhere: the step, a node above it
/// (its job, the steps of the job) or its `with:` has an anchor that an alias names (a `with:` which is an alias is
/// refused by [`with_input_edit`]). The edit would then change the other place too, which the check of the fix does
/// not see, since the alias itself does not change. Not in v2.
pub(crate) fn step_is_shared(root: &NodeRef, path: &[usize], aliased: &HashSet<String>) -> bool {
    let named = |n: &NodeRef| !n.anchor.is_empty() && aliased.contains(&n.anchor);
    let mut n = root;
    if named(n) {
        return true;
    }
    for &i in path {
        let Some(c) = n.content.get(i) else { return false };
        if named(c) {
            return true;
        }
        n = c;
    }
    mapping_entry(n, "with").is_some_and(|(_, w)| named(w))
}

/// `persistCredentialsFlowEdit`: the edit which puts the entry first in the flow mapping, in front of its first key,
/// or right after the braces of an empty one.
pub(crate) fn flow_mapping_edit(src: &[u8], idx: &SourceIndex, m: &NodeRef, entry: &str) -> Option<TextEdit> {
    let open = idx.offset(m.line, m.column)?;
    if open >= src.len() || src[open] != b'{' || !m.anchor.is_empty() {
        return None;
    }
    let Some(first) = m.content.first() else {
        return Some(TextEdit { start: open + 1, end: open + 1, new_text: format!(" {entry} ") });
    };
    let at = idx.offset(first.line, first.column)?;
    if at <= open || !first.anchor.is_empty() || first.kind != Kind::Scalar || first.tag != "!!str" {
        return None;
    }
    Some(TextEdit { start: at, end: at, new_text: format!("{entry}, ") })
}

/// `withInputEdit` (and `persistCredentialsEdit`, which is the same for the entry `persist-credentials: false`): the
/// edit which adds the input `key: value` to the `with:` of the step of the action, creating the mapping when the step
/// has none, with the path to the step in the document. `None` when the YAML is written in a way that cannot be edited
/// with certainty. The caller verifies the edited file ([`InputFixer::verify`]).
pub(crate) fn with_input_edit(
    steps: &StepMappings,
    src: &[u8],
    idx: &SourceIndex,
    a: &ExecAction,
    key: &str,
    value: &str,
) -> Option<(TextEdit, Vec<usize>)> {
    let uses = a.uses.as_ref()?;
    if !idx.valid {
        return None;
    }
    let found = steps.get(&(uses.pos.line, uses.pos.col))?;
    let (step, path) = (&found.node, &found.path);
    let (uses_key, uses_val) = mapping_entry(step, "uses")?;
    let entry = format!("{key}: {value}");
    let with = mapping_entry(step, "with");
    if step.style == Style::Flow {
        // A flow mapping is the whole step then, and a `with:` of it is a flow mapping too
        let edit = match with {
            None => flow_mapping_edit(src, idx, step, &format!("with: {{{entry}}}")),
            Some((_, wv)) if wv.kind == Kind::Mapping && wv.style == Style::Flow => {
                flow_mapping_edit(src, idx, wv, &entry)
            }
            _ => None,
        };
        return edit.map(|e| (e, path.clone()));
    }
    let nl = idx.newline();
    let edit = match with {
        None => {
            if uses_val.line != uses_key.line || uses_val.value.contains('\n') {
                return None;
            }
            let at = idx.line_end(uses_val.line);
            let pad = " ".repeat(uses_key.column - 1);
            TextEdit { start: at, end: at, new_text: format!("{nl}{pad}with:{nl}{pad}  {entry}") }
        }
        Some((wk, wv)) if wv.kind == Kind::Scalar && wv.tag == "!!null" && wv.value.is_empty() => {
            if wv.line != wk.line {
                return None;
            }
            let at = idx.line_end(wk.line);
            let pad = " ".repeat(wk.column - 1 + 2);
            TextEdit { start: at, end: at, new_text: format!("{nl}{pad}{entry}") }
        }
        Some((wk, wv)) if wv.kind == Kind::Mapping && wv.style != Style::Flow && !wv.content.is_empty() => {
            let first = &wv.content[0];
            if first.line == wk.line || mapping_entry(wv, key).is_some() {
                return None;
            }
            // Insert before the first entry but after the `with:` line, so that comments above the first entry stay
            // with it.
            if wk.line + 1 > idx.line_starts.len() {
                return None;
            }
            let at = idx.line_starts[wk.line]; // the start of the line after `with:`
            let pad = " ".repeat(first.column - 1);
            TextEdit { start: at, end: at, new_text: format!("{pad}{entry}{nl}") }
        }
        // with: { fetch-depth: 0 }, also over several lines. The entry goes first, in front of the first key (so that
        // comments and line breaks between the entries stay where they are)
        Some((_, wv)) if wv.kind == Kind::Mapping && wv.style == Style::Flow => {
            flow_mapping_edit(src, idx, wv, &entry)?
        }
        _ => return None,
    };
    Some((edit, path.clone()))
}

/// A fix which is not verified yet (`pendingPersistFix`, `pendingInputFix`).
struct Pending {
    /// The index of the finding in the findings of the rule.
    err: usize,
    edit: TextEdit,
    path: Vec<usize>,
    key: String,
    value: String,
}

/// The state of the fixes of a rule which adds an input under `with:`: the YAML tree of the file, built when the
/// first fix needs it, and the fixes to verify when the workflow is done.
pub(crate) struct InputFixer {
    src: Option<Vec<u8>>,
    idx: Option<SourceIndex>,
    doc: Option<Document>,
    bad: bool,
    steps: Option<StepMappings>,
    /// The anchors which an alias names.
    aliased: Option<HashSet<String>>,
    pending: Vec<Pending>,
    /// The reason of a finding whose step the fix does not edit.
    reason: &'static str,
}

impl InputFixer {
    /// The source of the file is needed to attach fixes. It can be `None`, in which case findings carry no fix.
    pub fn new(src: Option<&[u8]>, reason: &'static str) -> InputFixer {
        InputFixer {
            src: src.map(<[u8]>::to_vec),
            idx: None,
            doc: None,
            bad: false,
            steps: None,
            aliased: None,
            pending: Vec::new(),
            reason,
        }
    }

    fn no_fix(&self) -> NoFix {
        NoFix { code: NoFixCode::UnsupportedShape, reason: self.reason.to_string(), option: String::new() }
    }

    /// Reports the finding with `report_id` of the rule, and `attachFix`: puts the fix which adds `key: value` under
    /// the `with:` of the step of the action on it, or the reason why there is none. The fix is verified by
    /// [`InputFixer::verify`].
    #[allow(clippy::too_many_arguments)]
    pub fn report(
        &mut self,
        base: &mut RuleBase,
        id: &str,
        pos: Pos,
        msg: String,
        a: &ExecAction,
        (key, value): (&str, &str),
        description: String,
        unsafe_: bool,
    ) {
        match self.edit(a, key, value) {
            None => base.report_id(id, pos, msg),
            Some(Err(why)) => {
                base.report_id(id, pos, msg);
                base.no_fix_last(why);
            }
            Some(Ok((edit, path))) => {
                let fix = Fix { description, unsafe_, edits: vec![edit.clone()] };
                base.report_with_fix(id, pos, msg, Some(fix));
                let err = base.errs().len() - 1;
                self.pending.push(Pending { err, edit, path, key: key.to_string(), value: value.to_string() });
            }
        }
    }

    /// The edit of the fix and the path of the step, the reason when the fix does not edit the step, and `None` when
    /// there is no source.
    fn edit(&mut self, a: &ExecAction, key: &str, value: &str) -> Option<Result<(TextEdit, Vec<usize>), NoFix>> {
        let src = self.src.as_ref()?;
        let idx = self.idx.get_or_insert_with(|| SourceIndex::new(src));
        if self.doc.is_none() && !self.bad {
            match parse_yaml_first(src) {
                Ok(doc) => self.doc = Some(doc),
                Err(_) => self.bad = true,
            }
        }
        let Some(doc) = self.doc.as_ref().filter(|_| !self.bad) else { return Some(Err(self.no_fix())) };
        let steps = self.steps.get_or_insert_with(|| {
            let mut m = StepMappings::new();
            index_step_mappings(&doc.root, &mut Vec::new(), &mut m);
            m
        });
        let Some((edit, path)) = with_input_edit(steps, src, idx, a, key, value) else {
            return Some(Err(self.no_fix()));
        };
        let aliased = self.aliased.get_or_insert_with(|| {
            let mut m = HashSet::new();
            aliased_anchors(&doc.root, &mut m);
            m
        });
        if step_is_shared(&doc.root, &path, aliased) {
            return Some(Err(NoFix {
                code: NoFixCode::UnsupportedShape,
                reason: format!(
                    "the step shares its with: or itself with another place of the workflow through a YAML anchor and alias, and the fix would change that place too. add {key}: {value} under with: by hand"
                ),
                option: String::new(),
            }));
        }
        Some(Ok((edit, path)))
    }

    /// `VisitWorkflowPost`: verifies the fixes: the file must still be YAML with the input in the same step. The fixes
    /// are checked together, and a set which does not hold is split in halves, so that a file with many fixes is
    /// parsed once more, not once more for each.
    pub fn verify(&mut self, base: &mut RuleBase) {
        let pending = std::mem::take(&mut self.pending);
        let Some(src) = &self.src else { return };
        if pending.is_empty() {
            return;
        }
        let mut dropped = Vec::new();
        check(src, &pending, &mut dropped);
        if dropped.is_empty() {
            return;
        }
        let mut errs = base.take_errs();
        for i in dropped {
            errs[i].fix = None;
            errs[i].no_fix = Some(self.no_fix());
        }
        for e in errs {
            base.push(e);
        }
    }
}

fn check(src: &[u8], set: &[Pending], dropped: &mut Vec<usize>) {
    if fixes_hold(src, set) {
        return;
    }
    if set.len() == 1 {
        dropped.push(set[0].err);
        return;
    }
    let (a, b) = set.split_at(set.len() / 2);
    check(src, a, dropped);
    check(src, b, dropped);
}

/// `persistFixesHold`, `inputFixesHold`: applies the edits of the fixes together and tells whether the result is YAML
/// in which every step has its input.
fn fixes_hold(src: &[u8], fixes: &[Pending]) -> bool {
    let edits: Vec<TextEdit> = fixes.iter().map(|f| f.edit.clone()).collect();
    let Ok(ndoc) = parse_yaml_first(&apply_edits(src, &edits)) else { return false };
    fixes.iter().all(|f| {
        let Some(nstep) = follow_path(&ndoc.root, &f.path) else { return false };
        let Some((_, nwith)) = mapping_entry(&nstep, "with") else { return false };
        if nwith.kind != Kind::Mapping {
            return false;
        }
        mapping_entry(nwith, &f.key).is_some_and(|(_, v)| v.kind == Kind::Scalar && v.value == f.value)
    })
}
