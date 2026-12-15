//! invariants.go: the structural guarantees of an analyzed script.

use super::{KIND_PATH, Loc, Origin, Script, Word};

/// CheckInvariants verifies the structural guarantees of an analyzed script and exercises every helper. It is meant
/// for fuzzers and tests: it returns an error describing the first violated guarantee.
pub fn check_invariants(s: &Script) -> Result<(), String> {
    let n = s.source.len();
    let loc = |what: &str, l: &Loc| -> Result<(), String> {
        if l.offset > l.end || l.end > n || l.line < 1 || l.col < 1 {
            return Err(format!("{what}: bad location {l:?} for a script of {n} bytes"));
        }
        Ok(())
    };
    let word = |what: &str, w: Option<&Word>| -> Result<(), String> {
        let Some(w) = w else {
            return Ok(());
        };
        loc(what, &w.loc)?;
        let src = super::byte_slice(&s.source, w.loc.offset, w.loc.end);
        if w.raw != src {
            return Err(format!("{what}: raw {:?} is not the source {src:?}", w.raw));
        }
        Ok(())
    };
    for e in &s.exprs {
        loc("expr", &e.loc)?;
        if e.raw != super::byte_slice(&s.source, e.loc.offset, e.loc.end) {
            return Err(format!("expr: raw {:?} is not the source", e.raw));
        }
    }
    for c in &s.commands {
        loc("command", &c.loc)?;
        for w in &c.words {
            word("command word", Some(w))?;
        }
        if let Some(p) = c.pipeline
            && c.stage >= s.pipelines[p].stages.len()
        {
            return Err(format!("command {:?}: bad stage {}", c.name, c.stage));
        }
        if let Some(inst) = c.installs() {
            if inst.cmd != c.index {
                return Err("install of another command".to_string());
            }
            for p in &inst.packages {
                if p.kind.is_empty() || p.local != (p.kind == KIND_PATH) {
                    return Err(format!("bad package {p:?}"));
                }
            }
        }
        let _ = c.publishes();
        let _ = c.verb();
        let _ = c.has_flag(&["-a", "--all"]);
    }
    for r in &s.redirects {
        loc("redirect", &r.loc)?;
        word("redirect target", r.target.as_deref())?;
    }
    for p in &s.pipelines {
        loc("pipeline", &p.loc)?;
        if p.stages.len() < 2 {
            return Err(format!("pipeline of {} stages", p.stages.len()));
        }
    }
    for a in &s.assignments {
        loc("assignment", &a.loc)?;
        word("assignment value", a.value.as_ref())?;
    }
    let _ = s.writes_to(&["GITHUB_ENV", "GITHUB_PATH", "GITHUB_OUTPUT", "GITHUB_STATE"]);
    let _ = s.shell_pipes();
    let o = Origin { line: 3, col: 7, literal: true, indent: 4, ..Default::default() };
    for off in [0, n / 2, n, n + 10] {
        let p = s.position(&o, off);
        if p.line < 1 || p.col < 1 {
            return Err(format!("position {p:?} for offset {off}"));
        }
    }
    Ok(())
}
