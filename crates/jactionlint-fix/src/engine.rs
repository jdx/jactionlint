//! The choice of the fixes of a pass and their application to the text (the parts of fix.go which do not lint).

use std::cmp::Ordering;
use std::collections::{BTreeMap, HashSet};

use jactionlint_core::error::EditSet;
use jactionlint_core::{Error, Fix, TextEdit};

use crate::verify::verify_fix;

/// `FixMode`: which automatic fixes are applied.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum FixMode {
    /// The fixes which do not change the behavior of the workflow.
    Safe,
    /// The safe fixes and the ones which may change the behavior of the workflow.
    Unsafe,
}

/// `maxFixPasses`: how many times a file is fixed and linted again at most.
pub const MAX_FIX_PASSES: usize = 10;

/// `fixPriority`: the order in which the fixes of different rules claim the text when their edits overlap: the lower
/// the number, the earlier. IDs which are not listed come after the listed ones, in alphabetical order.
pub fn fix_rank(id: &str) -> i32 {
    match id {
        "template-injection" => 10,
        "insecure-commands" => 20,
        "artipacked" => 30,
        "bot-conditions" => 40,
        "unpinned-uses" => 50,
        "self-repository" => 60,
        "obfuscation" => 70,
        "missing-permissions" => 80,
        "missing-timeout" => 90,
        "anonymous-definition" => 100,
        "unused-ignore" => 900,
        _ => 500,
    }
}

/// `plannedFix`: a fix chosen for a pass.
#[derive(Debug, Clone)]
pub struct PlannedFix<'a> {
    /// The ID of the rule which reported the error.
    pub id: String,
    pub err: &'a Error,
    pub fix: &'a Fix,
    pub line: usize,
}

impl<'a> PlannedFix<'a> {
    fn new(e: &'a Error, fix: &'a Fix) -> PlannedFix<'a> {
        let id = if e.id.is_empty() { e.kind.clone() } else { e.id.clone() };
        PlannedFix { id, err: e, fix, line: e.line }
    }

    fn first_start(&self) -> isize {
        self.fix.edits.iter().map(|e| e.start as isize).min().unwrap_or(-1)
    }
}

/// `planFixes`: the fixes to apply in one pass. A fix is chosen when it is allowed by the mode and by `only` (when it
/// is not empty), is valid for the source, and none of its edits conflict with the fixes chosen before it. Fixes are
/// considered in a fixed order (safe before unsafe, then by [`fix_rank`], then by rule ID, then by position), so the
/// result does not depend on the order of the errors. The fixes which lost to another are returned as dropped.
pub fn plan_fixes<'a>(
    src: &[u8],
    errs: &'a [Error],
    mode: FixMode,
    only: &HashSet<String>,
    banned: &HashSet<String>,
) -> (Vec<PlannedFix<'a>>, Vec<PlannedFix<'a>>) {
    let mut cands: Vec<PlannedFix<'a>> = Vec::new();
    for e in errs {
        let Some(f) = &e.fix else { continue };
        if (f.unsafe_ && mode != FixMode::Unsafe) || !f.valid_for(src) {
            continue;
        }
        let p = PlannedFix::new(e, f);
        if (!only.is_empty() && !only.contains(&p.id)) || banned.contains(&p.id) {
            continue;
        }
        cands.push(p);
    }
    cands.sort_by(|a, b| {
        a.fix
            .unsafe_
            .cmp(&b.fix.unsafe_)
            .then_with(|| fix_rank(&a.id).cmp(&fix_rank(&b.id)))
            .then_with(|| a.id.cmp(&b.id))
            .then_with(|| a.first_start().cmp(&b.first_start()))
            .then(a.line.cmp(&b.line))
            .then_with(|| a.err.message.cmp(&b.err.message))
    });

    let mut edits = EditSet::default();
    let (mut chosen, mut dropped) = (Vec::new(), Vec::new());
    for p in cands {
        if p.fix.edits.iter().any(|e| edits.conflicts(e)) {
            dropped.push(p);
            continue;
        }
        // The edits of one fix may conflict with each other; they are added one by one like before, so the later
        // ones are not checked against the earlier ones of the same fix
        for e in &p.fix.edits {
            edits.add(e);
        }
        chosen.push(p);
    }
    (chosen, dropped)
}

/// `editsOf`: the distinct edits of the fixes.
pub fn edits_of(fixes: &[PlannedFix]) -> Vec<TextEdit> {
    let mut edits = Vec::new();
    let mut seen: HashSet<(usize, usize, &str)> = HashSet::new();
    for p in fixes {
        for e in &p.fix.edits {
            if seen.insert((e.start, e.end, e.new_text.as_str())) {
                edits.push(e.clone());
            }
        }
    }
    edits
}

/// `applyEdits`: the source with the edits, which do not conflict, applied.
pub fn apply_edits(src: &[u8], edits: &[TextEdit]) -> Vec<u8> {
    let mut sorted: Vec<&TextEdit> = edits.iter().collect();
    sorted.sort_by(|a, b| a.start.cmp(&b.start).then(a.end.cmp(&b.end)));
    let mut out = Vec::with_capacity(src.len());
    let mut pos = 0;
    for e in sorted {
        out.extend_from_slice(&src[pos..e.start]);
        out.extend_from_slice(e.new_text.as_bytes());
        pos = e.end;
    }
    out.extend_from_slice(&src[pos..]);
    out
}

/// `applyFixes`: the fixes of the errors applied to the source (see [`plan_fixes`]), and how many. The source comes
/// back as it is when nothing was applied. It does not check the result.
pub fn apply_fixes(src: &[u8], errs: &[Error], mode: FixMode) -> (Vec<u8>, usize) {
    let (chosen, _) = plan_fixes(src, errs, mode, &HashSet::new(), &HashSet::new());
    if chosen.is_empty() {
        return (src.to_vec(), 0);
    }
    (apply_edits(src, &edits_of(&chosen)), chosen.len())
}

/// `applyVerified`: the chosen fixes applied and checked with [`verify_fix`]. When the result is bad it keeps the
/// fixes one by one, which are checked on their own, and refuses the ones whose edits break the file. The refused
/// fixes are returned with the reason, by rule ID.
pub fn apply_verified<'a>(
    src: &[u8],
    chosen: Vec<PlannedFix<'a>>,
) -> (Vec<u8>, Vec<PlannedFix<'a>>, BTreeMap<String, String>) {
    let all = edits_of(&chosen);
    let out = apply_edits(src, &all);
    if verify_fix(src, &out, &all).is_ok() {
        return (out, chosen, BTreeMap::new());
    }
    let mut refused = BTreeMap::new();
    let mut accepted: Vec<PlannedFix<'a>> = Vec::new();
    let mut out = src.to_vec();
    for p in chosen {
        let mut try_: Vec<PlannedFix<'a>> = accepted.clone();
        try_.push(p.clone());
        let edits = edits_of(&try_);
        let next = apply_edits(src, &edits);
        if let Err(err) = verify_fix(src, &next, &edits) {
            refused
                .entry(p.id.clone())
                .or_insert_with(|| format!("the fix at line {} would damage the file: {err}", p.line));
            continue;
        }
        accepted = try_;
        out = next;
    }
    (out, accepted, refused)
}

/// `ruleIDsOf`: the distinct rule IDs of the fixes, sorted.
pub fn rule_ids_of(fixes: &[PlannedFix]) -> Vec<String> {
    let mut ids: Vec<String> = fixes.iter().map(|f| f.id.clone()).collect();
    ids.sort();
    ids.dedup();
    ids
}

/// The order of [`plan_fixes`], for tests.
pub fn compare_planned(a: &PlannedFix, b: &PlannedFix) -> Ordering {
    a.fix.unsafe_.cmp(&b.fix.unsafe_).then_with(|| fix_rank(&a.id).cmp(&fix_rank(&b.id))).then_with(|| a.id.cmp(&b.id))
}

#[cfg(test)]
mod tests;
