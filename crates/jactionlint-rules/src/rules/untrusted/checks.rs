//! What the outcome of a check in a run script does to the rest of the script and to the step, for
//! `untrusted-artifact`: whether the step ends with a failure, and which commands after the check do not run.
//!
//! The rule cannot tell which outcome of a check is the bad data: `grep -qE '^[0-9]+$' id` succeeds on good data, `grep
//! -qE '[^0-9]' id` and `[[ ! $id =~ ^[0-9]+$ ]]` on bad data. A check counts when one of its outcomes ends the step
//! with a failure, or skips the command after it; a check in a part of the script that may not run (a branch, the right
//! of `&&` or `||`, the body of a loop, or a function at a call in one) counts only when that also holds when the part
//! does not run. The script is walked as the shell runs it (the parsed tree, not the text): `set -e` and `pipefail` as
//! the shell and the `set` commands before the check leave them (with both states when a `set` may not run), the places
//! where the shell ignores `set -e` (`if`, `while`, `!`, the left of `&&` and `||`), the branches that run after each
//! outcome, and the subshells, substitutions and background jobs whose exit and status do not reach the script.

use jactionlint_shell::runscript::{Script, supports_shell};
use jactionlint_shell::syntax::{
    BinCmdOperator, CallExpr, CmdSubst, Command as Cmd, File, FuncDecl, IfClause, Node, Stmt, Word, parse, walk,
};
use jactionlint_workflow::ast::{Exec, Step};

use super::code::{set_options, shell_options, validation_matches, validation_offsets};
use crate::support::run_context::analyze_run;

/// `set -e` (errexit) and `set -o pipefail`.
type Opts = (bool, bool);

/// The checks of the run script of a step (see [`super::code::validation_offsets`]) and what their outcomes do.
#[derive(Default)]
pub struct Checks {
    fates: Vec<Fate>,
    /// The bodies of the functions of the script, which a check that the rule did not follow at every call of its
    /// function (see [`Fate::cut`]) does not hold back.
    funcs: Vec<(usize, usize)>,
}

struct Fate {
    /// The offset of the check in the script.
    start: usize,
    /// One of its outcomes ends the step with a failure, whatever options are on at the check.
    stops: bool,
    /// For each state of the options at the check, for each outcome, the ranges of the script that do not run.
    skipped: Vec<[Vec<(usize, usize)>; 2]>,
    /// For each state of the options at the check and each part of the script that holds it and may not run (see
    /// [`Gap`]), the ranges of the script that do not run when that part does not.
    absent: Vec<Vec<(usize, usize)>>,
    /// From the check, and from each call of the function it is in, to the end of the statement it is in, in the
    /// innermost list of statements that is not a substitution. A command of that statement after the check or the
    /// call is guarded by it or reads what it lets through (`grep -qE ... && cmd`, `echo "X=$(grep -E '^[0-9]+$' f)"
    /// >> "$GITHUB_ENV"`); one before the call ran before the check.
    sentences: Vec<(usize, usize)>,
    /// The stages of a pipeline after the stage of the check, or of a call of the function it is in, which run beside
    /// it, whatever its outcome: only the output of the pipeline is what the check lets through.
    concurrent: Vec<(usize, usize)>,
    /// The bodies of the functions on the way (see [`Run::bodies`]). A command in one runs at each call of the
    /// function, and the ranges above hold it back only at the call of this way.
    bodies: Vec<(usize, usize)>,
    /// The rule did not follow every way the check runs (see [`runs`]): it stops the step no more, and holds back no
    /// command of a function.
    cut: bool,
}

impl Checks {
    /// The checks of the step, a run step whose shell is its `shell:` or else `default_shell`. A script that cannot
    /// be analyzed has the checks of its text, each of which counts as stopping the step and skipping all of the
    /// script after it.
    pub fn of(s: &Step, default_shell: Option<&str>) -> Checks {
        let Some(Exec::Run(e)) = &s.exec else { return Checks::default() };
        let blanket = |starts: Vec<usize>| Checks {
            fates: starts
                .into_iter()
                .map(|start| Fate {
                    start,
                    stops: true,
                    skipped: vec![[vec![(start, usize::MAX)], Vec::new()]],
                    absent: Vec::new(),
                    sentences: Vec::new(),
                    concurrent: Vec::new(),
                    bodies: Vec::new(),
                    cut: false,
                })
                .collect(),
            funcs: Vec::new(),
        };
        let shell = e.shell.as_ref().map(|s| s.value.as_str()).or(default_shell).unwrap_or("");
        let Some(analyzed) = analyze_run(Some(e)).filter(|_| supports_shell(shell)) else {
            return blanket(validation_offsets(s));
        };
        let script = &analyzed.script;
        let starts: Vec<usize> = validation_matches(script).into_iter().map(|(start, _)| start).collect();
        let Some(file) = parse_like(script) else { return blanket(starts) };
        let opts0 = shell_options(shell);
        let fates = starts
            .into_iter()
            .flat_map(|start| {
                // a check in a function runs where the function is called, and not at all when it is not
                let (runs, cut) = runs(&file, start);
                if runs.is_empty() {
                    return vec![Fate {
                        start,
                        stops: false,
                        skipped: vec![[Vec::new(), Vec::new()]],
                        absent: Vec::new(),
                        sentences: Vec::new(),
                        concurrent: Vec::new(),
                        bodies: Vec::new(),
                        cut,
                    }];
                }
                runs.iter().map(|run| fate(&file, start, run, opts0, cut)).collect()
            })
            .collect();
        let mut funcs = Vec::new();
        walk(Node::File(&file), &mut |n| {
            if let Some(Node::FuncDecl(f)) = n {
                funcs.push((f.body.pos().offset(), f.body.end().offset()));
            }
            n.is_some()
        });
        Checks { fates, funcs }
    }

    /// The offsets of the checks.
    pub fn starts(&self) -> impl Iterator<Item = usize> + '_ {
        self.fates.iter().map(|f| f.start)
    }

    /// A check at the offset `from` or after it ends the step with a failure on one of its outcomes, and when the part
    /// of the script that holds it does not run.
    pub fn stops_step(&self, from: usize) -> bool {
        self.fates.iter().any(|f| f.start >= from && f.stops)
    }

    /// A check at the offset `from` or after it, and before `off`, keeps the command at `off` from running on one of
    /// its outcomes, or is in the same statement, after it or after the call of the function it is in. A command in a
    /// later stage of the pipeline of the check runs beside it whatever its outcome (`grep -Eq ... f | bash run.sh`);
    /// `output` asks for the output of that pipeline instead (a write of it to `$GITHUB_ENV`), which is what the check
    /// lets through. A check in a part of the script that may not run (`if [ -f sums ]; then sha256sum -c sums; fi`)
    /// holds back only a command that does not run either when that part does not. A command in the body of a function
    /// that holds the check runs at each call of the function, so each way the check runs through that body must hold
    /// it back (`check || true; check` does not).
    pub fn blocks(&self, from: usize, off: usize, output: bool) -> bool {
        let at = |r: &[(usize, usize)]| r.iter().any(|&(a, b)| a <= off && off < b);
        let holds = |f: &Fate| {
            f.start >= from
                && f.start < off
                && ((f.sentences.iter().any(|&(a, b)| a < off && off < b) && (output || !at(&f.concurrent)))
                    || f.skipped.iter().all(|o| o.iter().any(|r| at(r))))
                && f.absent.iter().all(|r| at(r))
        };
        let inside = |f: &Fate| at(&f.bodies);
        self.fates.iter().any(|f| {
            holds(f)
                && !(f.cut && at(&self.funcs))
                && (!inside(f) || self.fates.iter().filter(|g| g.start == f.start && inside(g)).all(holds))
        })
    }
}

/// The tree of the script, with the offsets of the script: the `${{ }}` expressions are replaced with words of the
/// same length, as the analyzer does, and the `\r` of a CRLF with a space.
fn parse_like(script: &Script) -> Option<File> {
    let mut b = script.source.clone().into_bytes();
    for e in &script.exprs {
        if e.loc.end > e.loc.offset && e.loc.end <= b.len() {
            b[e.loc.offset] = b'X';
            b[e.loc.offset + 1..e.loc.end].fill(b'_');
        }
    }
    for i in 0..b.len().saturating_sub(1) {
        if b[i] == b'\r' && b[i + 1] == b'\n' {
            b[i] = b' ';
        }
    }
    parse(&String::from_utf8(b).ok()?).ok()
}

fn has(pos: usize, end: usize, off: usize) -> bool {
    pos <= off && off < end
}

fn stmt_has(s: &Stmt, off: usize) -> bool {
    has(s.pos().offset(), s.end().offset(), off)
}

fn list_has(stmts: &[Stmt], off: usize) -> bool {
    stmts.iter().any(|s| stmt_has(s, off))
}

/// The name of a simple command as written, "" when it is not a literal.
fn call_name(c: &CallExpr) -> String {
    c.args.first().map(Word::lit).unwrap_or_default()
}

/// One way the check runs.
#[derive(Clone, Default)]
struct Run {
    /// The check, then, when it is in the body of a function, a call of that function after its declaration, and so on
    /// while the call is in a function, up to a call in the script itself; each with the offset of the innermost
    /// function whose body holds it.
    chain: Vec<(usize, Option<usize>)>,
    /// The range of the body of the function of each place of `chain` that is in one.
    bodies: Vec<(usize, usize)>,
    /// The parts of the script and of the bodies on the way that hold a place of `chain` and may not run.
    gaps: Vec<Gap>,
}

/// A part of the script that holds a place where the check runs, and may not run when the command around it does:
/// a branch of an `if` or a `case`, the right of `&&` or `||`, the body of a loop.
#[derive(Clone, Copy)]
struct Gap {
    /// The index in [`Run::chain`] of the place.
    level: usize,
    /// The range of the command around it (the whole `if`, the list, the loop).
    cmd: (usize, usize),
    /// The range of the part.
    part: (usize, usize),
    /// The status of the command when the part does not run: a failure for the right of `&&`.
    fails: bool,
}

/// The ways the check at the offset runs: each call of a function on the way after its declaration (up to 64 places,
/// 8 functions deep), and whether there were more. None when a function on the way is not called.
fn runs(file: &File, start: usize) -> (Vec<Run>, bool) {
    fn go(file: &File, off: usize, mut run: Run, out: &mut Vec<Run>, budget: &mut usize, cut: &mut bool) {
        if run.chain.len() >= 8 || *budget == 0 {
            *cut = true;
            return;
        }
        *budget -= 1;
        let f = func_at(file, off);
        let level = run.chain.len();
        let root = f.map_or(Node::File(file), |f| Node::Stmt(&f.body));
        run.gaps.extend(gaps(root, off, level));
        let Some(f) = f else {
            run.chain.push((off, None));
            out.push(run);
            return;
        };
        run.chain.push((off, Some(f.pos().offset())));
        run.bodies.push((f.body.pos().offset(), f.body.end().offset()));
        for call in calls(file, f) {
            go(file, call, run.clone(), out, budget, cut);
        }
    }
    let (mut out, mut cut) = (Vec::new(), false);
    go(file, start, Run::default(), &mut out, &mut 64, &mut cut);
    (out, cut)
}

/// The parts of the tree that hold the offset, the place at `level`, and may not run when the command around them does.
fn gaps(root: Node<'_>, off: usize, level: usize) -> Vec<Gap> {
    let span = |stmts: &[Stmt]| match (stmts.first(), stmts.last()) {
        (Some(a), Some(b)) => (a.pos().offset(), b.end().offset()),
        _ => (0, 0),
    };
    let mut out = Vec::new();
    walk(root, &mut |n| {
        let Some(n) = n else { return false };
        if !has(n.pos().offset(), n.end().offset(), off) {
            return false;
        }
        let Node::Stmt(Stmt { cmd: Some(c), .. }) = n else { return true };
        let part = match c {
            Cmd::IfClause(i) => {
                // the condition of the `if` runs; a branch, or an `elif` and what follows it, may not
                let mut i: &IfClause = i;
                let mut first = true;
                loop {
                    if list_has(&i.cond, off) {
                        break (!first).then(|| ((i.pos().offset(), i.end().offset()), false));
                    }
                    if list_has(&i.then, off) {
                        break Some((span(&i.then), false));
                    }
                    let Some(e) = &i.else_ else { break None };
                    i = e;
                    first = false;
                }
            }
            Cmd::BinaryCmd(b)
                if matches!(b.op, BinCmdOperator::AndStmt | BinCmdOperator::OrStmt) && stmt_has(&b.y, off) =>
            {
                Some(((b.y.pos().offset(), b.y.end().offset()), b.op == BinCmdOperator::AndStmt))
            }
            Cmd::WhileClause(w) if list_has(&w.do_, off) => Some((span(&w.do_), false)),
            Cmd::ForClause(f) if list_has(&f.do_, off) => Some((span(&f.do_), false)),
            Cmd::CaseClause(cc) => cc
                .items
                .iter()
                .find(|i| has(i.pos().offset(), i.end().offset(), off))
                .map(|i| ((i.pos().offset(), i.end().offset()), false)),
            _ => None,
        };
        if let Some((part, fails)) = part {
            out.push(Gap { level, cmd: (c.pos().offset(), c.end().offset()), part, fails });
        }
        true
    });
    out
}

/// The innermost function whose body holds the offset.
fn func_at(file: &File, off: usize) -> Option<&FuncDecl> {
    let mut found = None;
    walk(Node::File(file), &mut |n| {
        let Some(n) = n else { return false };
        if !has(n.pos().offset(), n.end().offset(), off) {
            return false;
        }
        if let Node::FuncDecl(f) = n
            && stmt_has(&f.body, off)
        {
            found = Some(f);
        }
        true
    });
    found
}

/// The offsets of the simple commands after the declaration of the function that are named like it.
fn calls(file: &File, f: &FuncDecl) -> Vec<usize> {
    let Some(name) = f.name.as_ref().map(|n| &n.value) else { return Vec::new() };
    let after = f.end().offset();
    let mut out = Vec::new();
    walk(Node::File(file), &mut |n| {
        let Some(n) = n else { return false };
        if let Node::CallExpr(c) = n
            && c.pos().offset() >= after
            && call_name(c) == *name
        {
            out.push(c.pos().offset());
        }
        true
    });
    out.sort_unstable();
    out
}

/// What the outcomes of the check at `start` do on one way it runs; `cut` when [`runs`] did not follow every way.
fn fate(file: &File, start: usize, run: &Run, opts0: Opts, cut: bool) -> Fate {
    let (top, _) = run.chain[run.chain.len() - 1];
    let mut states = vec![opts0];
    opts_before(&file.stmts, top, &mut states, false);
    // a function runs with the options of its call, and the `set` commands of its body before the place in it
    // change them
    for &(off, _) in run.chain[..run.chain.len() - 1].iter().rev() {
        if let Some(f) = func_at(file, off) {
            opts_in(&f.body, off, &mut states, false);
        }
    }
    let mut stops = true;
    let mut skipped = Vec::new();
    let mut absent = Vec::new();
    // the same on each walk: that of each place to the statement and the pipeline of it
    let mut sentences = vec![(0, 0); run.chain.len()];
    let mut concurrent = vec![Vec::new(); run.chain.len()];
    for &(errexit, pipefail) in &states {
        // the places of the chain from the one at `from`, which ends as the outcome, or as the gap when it does not
        // run; each call of the function the place is in ends as its body does. The ranges that do not run, and
        // whether the step ends with a failure.
        let mut follow = |from: usize, fail: bool, gap: Option<Gap>| {
            let mut body = None;
            for (k, &(off, func)) in run.chain.iter().enumerate().skip(from) {
                let gap = gap.filter(|_| k == from);
                let mut sim = Sim {
                    off: gap.map_or(off, |g| g.cmd.0),
                    fail,
                    errexit,
                    pipefail,
                    skipped: Vec::new(),
                    sentence_end: off,
                    concurrent: Vec::new(),
                    func,
                    leaf: body.take(),
                    body: None,
                    gap,
                };
                let r = sim.list(&file.stmts, false, true);
                if gap.is_none() {
                    sentences[k] = (off, sim.sentence_end);
                    concurrent[k] = std::mem::take(&mut sim.concurrent);
                }
                if func.is_some() {
                    body = sim.body.take();
                    continue;
                }
                let stop = match r {
                    Some(Up::Exit { fail, at, .. }) => {
                        sim.skipped.push((at, usize::MAX));
                        fail
                    }
                    Some(Up::Status(f)) => f,
                    None => {
                        // not found in the tree: as the text says
                        sim.skipped.push((start, usize::MAX));
                        true
                    }
                };
                return (sim.skipped, stop);
            }
            (Vec::new(), false)
        };
        let [(f, f_stop), (p, p_stop)] = [true, false].map(|fail| follow(0, fail, None));
        let mut stop = f_stop || p_stop;
        // and when a part that holds it does not run, nor the bodies of the functions it is in below that part
        for g in &run.gaps {
            let (mut r, s) = follow(g.level, false, Some(*g));
            r.extend_from_slice(&run.bodies[..g.level]);
            stop &= s;
            absent.push(r);
        }
        stops &= stop;
        skipped.push([f, p]);
    }
    Fate {
        start,
        stops: stops && !cut,
        skipped,
        absent,
        sentences,
        concurrent: concurrent.concat(),
        bodies: run.bodies.clone(),
        cut,
    }
}

/// The options at the offset: the `set` commands of the statements before it apply to every state, or add a state
/// when they may not run (`cond`). Those of a subshell, a pipeline stage or a background job before it do not.
fn opts_before(stmts: &[Stmt], off: usize, states: &mut Vec<Opts>, cond: bool) -> bool {
    for st in stmts {
        if stmt_has(st, off) {
            opts_in(st, off, states, cond);
            return true;
        }
        if st.pos().offset() > off {
            break;
        }
        apply_sets(st, states, cond);
    }
    false
}

/// [`opts_before`] in the statement that holds the offset.
fn opts_in(st: &Stmt, off: usize, states: &mut Vec<Opts>, cond: bool) {
    let Some(c) = &st.cmd else { return };
    match c {
        Cmd::Block(b) => {
            opts_before(&b.stmts, off, states, cond);
        }
        Cmd::Subshell(b) => {
            opts_before(&b.stmts, off, states, cond);
        }
        Cmd::IfClause(i) => {
            let mut i: &IfClause = i;
            let mut first = true;
            loop {
                if opts_before(&i.cond, off, states, cond || !first) {
                    return;
                }
                if list_has(&i.then, off) {
                    opts_before(&i.then, off, states, true);
                    return;
                }
                let Some(e) = &i.else_ else { return };
                i = e;
                first = false;
            }
        }
        Cmd::BinaryCmd(b) => {
            let pipe = matches!(b.op, BinCmdOperator::Pipe | BinCmdOperator::PipeAll);
            if stmt_has(&b.x, off) {
                opts_in(&b.x, off, states, cond);
            } else {
                if !pipe {
                    apply_sets(&b.x, states, cond);
                }
                opts_in(&b.y, off, states, cond || !pipe);
            }
        }
        Cmd::WhileClause(w) => {
            if !opts_before(&w.cond, off, states, cond) {
                opts_before(&w.do_, off, states, true);
            }
        }
        Cmd::ForClause(f) => {
            opts_before(&f.do_, off, states, true);
        }
        Cmd::CaseClause(cc) => {
            for item in &cc.items {
                if list_has(&item.stmts, off) {
                    opts_before(&item.stmts, off, states, true);
                }
            }
        }
        Cmd::FuncDecl(f) => opts_in(&f.body, off, states, true),
        Cmd::TimeClause(t) => {
            if let Some(s) = &t.stmt {
                opts_in(s, off, states, cond);
            }
        }
        _ => {}
    }
}

/// Applies the `set` commands of a statement that runs before the offset (see [`opts_before`]).
fn apply_sets(st: &Stmt, states: &mut Vec<Opts>, cond: bool) {
    if st.background || st.coprocess {
        return;
    }
    let Some(c) = &st.cmd else { return };
    match c {
        Cmd::CallExpr(ce) if call_name(ce) == "set" => {
            let words: Vec<String> = ce.args[1..].iter().map(Word::lit).collect();
            let words: Vec<&str> = words.iter().map(String::as_str).collect();
            let mut next: Vec<Opts> = states
                .iter()
                .map(|&(mut e, mut p)| {
                    set_options(&words, &mut e, &mut p);
                    (e, p)
                })
                .collect();
            if cond {
                next.extend(states.iter().copied());
            }
            next.sort();
            next.dedup();
            *states = next;
        }
        Cmd::Block(b) => b.stmts.iter().for_each(|s| apply_sets(s, states, cond)),
        Cmd::IfClause(i) => {
            let mut i: &IfClause = i;
            let mut first = true;
            loop {
                i.cond.iter().for_each(|s| apply_sets(s, states, cond || !first));
                i.then.iter().for_each(|s| apply_sets(s, states, true));
                let Some(e) = &i.else_ else { break };
                i = e;
                first = false;
            }
        }
        Cmd::BinaryCmd(b) if !matches!(b.op, BinCmdOperator::Pipe | BinCmdOperator::PipeAll) => {
            apply_sets(&b.x, states, cond);
            apply_sets(&b.y, states, true);
        }
        Cmd::WhileClause(w) => {
            w.cond.iter().for_each(|s| apply_sets(s, states, cond));
            w.do_.iter().for_each(|s| apply_sets(s, states, true));
        }
        Cmd::ForClause(f) => f.do_.iter().for_each(|s| apply_sets(s, states, true)),
        Cmd::CaseClause(cc) => cc.items.iter().flat_map(|i| &i.stmts).for_each(|s| apply_sets(s, states, true)),
        // a function may be called before the check
        Cmd::FuncDecl(f) => apply_sets(&f.body, states, true),
        Cmd::TimeClause(t) => {
            if let Some(s) = &t.stmt {
                apply_sets(s, states, cond);
            }
        }
        _ => {}
    }
}

/// How a construct ends after the outcome of the check.
#[derive(Clone, Copy)]
enum Up {
    /// The shell leaves at the offset, with a failure or not (a subshell only leaves itself); or, with `ret`, the
    /// function it is in returns.
    Exit { fail: bool, at: usize, ret: bool },
    /// The construct ends with a failure (true) or not, and the shell goes on.
    Status(bool),
}

/// How the body of a function ends after the outcome of the check, and the ranges it skips: when its call is not
/// tested (`set -e` applies), and when it is.
type Body = [(Up, Vec<(usize, usize)>); 2];

/// The walk of one outcome of the check at `off` under one state of the options.
struct Sim {
    off: usize,
    /// The outcome: the check fails.
    fail: bool,
    errexit: bool,
    pipefail: bool,
    skipped: Vec<(usize, usize)>,
    sentence_end: usize,
    /// See [`Fate::concurrent`].
    concurrent: Vec<(usize, usize)>,
    /// The offset of the innermost function whose body holds `off`: the walk records how its body ends in `body`.
    func: Option<usize>,
    /// How the body of the function called at `off` ends, when not tested (`set -e` applies) and when tested, and
    /// what it skips; `None` when `off` is the check.
    leaf: Option<Body>,
    /// See `func`.
    body: Option<Body>,
    /// The walk of the gap that does not run instead of the outcome of the check (`off` is the command around it),
    /// which ends with its status.
    gap: Option<Gap>,
}

impl Sim {
    /// A command that ends with the status: `set -e` leaves when it fails where the shell does not ignore it (`sup`).
    fn fresh(&self, fail: bool, sup: bool, at: usize) -> Up {
        if fail && self.errexit && !sup { Up::Exit { fail: true, at, ret: false } } else { Up::Status(fail) }
    }

    /// The command at `off`: the check, or the call of the function that holds it, which ends as its body does.
    fn leaf(&mut self, sup: bool, at: usize) -> Up {
        let Some(leaf) = &self.leaf else { return self.fresh(self.fail, sup, at) };
        let (r, skipped) = &leaf[usize::from(sup || !self.errexit)];
        let r = *r;
        self.skipped.extend(skipped.iter().copied());
        match r {
            Up::Exit { fail, .. } => Up::Exit { fail, at, ret: false },
            Up::Status(f) => self.fresh(f, sup, at),
        }
    }

    fn skip(&mut self, stmts: &[Stmt]) {
        if let (Some(a), Some(b)) = (stmts.first(), stmts.last()) {
            self.skipped.push((a.pos().offset(), b.end().offset()));
        }
    }

    /// The list of statements that holds the check; `None` when none does. The status of a list is the one of its
    /// last statement.
    fn list(&mut self, stmts: &[Stmt], sup: bool, sentence: bool) -> Option<Up> {
        let k = stmts.iter().position(|s| stmt_has(s, self.off))?;
        if sentence {
            self.sentence_end = stmts[k].end().offset();
        }
        Some(match self.stmt(&stmts[k], sup)? {
            Up::Status(f) if k + 1 == stmts.len() => Up::Status(f),
            Up::Status(_) => Up::Status(false),
            e => e,
        })
    }

    fn stmt(&mut self, st: &Stmt, sup: bool) -> Option<Up> {
        let sup = sup || st.negated;
        let r = match &st.cmd {
            Some(c) if self.gap.is_some_and(|g| g.cmd == (c.pos().offset(), c.end().offset())) => {
                let g = self.gap?;
                self.skipped.push(g.part);
                match c {
                    // an `if` with two branches runs the other one
                    Cmd::IfClause(i) => match i.else_.as_deref() {
                        Some(e) if e.cond.is_empty() && list_has(&i.then, g.part.0) => {
                            self.run_list(&e.then, sup, true)
                        }
                        Some(e) if e.cond.is_empty() => self.run_list(&i.then, sup, false),
                        _ => Up::Status(false),
                    },
                    _ => Up::Status(g.fails),
                }
            }
            Some(c) => self.cmd(c, sup)?,
            None => self.leaf(sup, st.pos().offset()),
        };
        if st.background || st.coprocess {
            // a job of its own
            if let Up::Exit { at, .. } = r {
                self.skipped.push((at, st.end().offset()));
            }
            return Some(Up::Status(false));
        }
        Some(match r {
            Up::Status(f) if st.negated => Up::Status(!f),
            r => r,
        })
    }

    fn cmd(&mut self, c: &Cmd, sup: bool) -> Option<Up> {
        let pos = c.pos().offset();
        match c {
            Cmd::Block(b) => self.list(&b.stmts, sup, true),
            Cmd::Subshell(b) => {
                let end = b.end().offset();
                Some(match self.list(&b.stmts, sup, true)? {
                    Up::Exit { fail, at, .. } => {
                        self.skipped.push((at, end));
                        self.fresh(fail, sup, end)
                    }
                    Up::Status(f) => self.fresh(f, sup, end),
                })
            }
            Cmd::IfClause(i) => self.if_clause(i, sup),
            Cmd::BinaryCmd(b) => match b.op {
                BinCmdOperator::AndStmt | BinCmdOperator::OrStmt => {
                    let and = b.op == BinCmdOperator::AndStmt;
                    if !stmt_has(&b.x, self.off) {
                        return self.stmt(&b.y, sup);
                    }
                    let r = self.stmt(&b.x, true)?;
                    let Up::Status(f) = r else { return Some(r) };
                    // && runs the right side after a success, || after a failure
                    if f != and {
                        return Some(self.run(&b.y, sup, f));
                    }
                    self.skip(std::slice::from_ref(&b.y));
                    Some(Up::Status(f))
                }
                _ => {
                    // a stage runs in a subshell; the status of the pipeline is the one of the last stage, or with
                    // pipefail of any that fails
                    let last = !stmt_has(&b.x, self.off);
                    let st = if last { &b.y } else { &b.x };
                    if !last {
                        self.concurrent.push((b.y.pos().offset(), b.y.end().offset()));
                    }
                    let f = match self.stmt(st, sup)? {
                        Up::Exit { fail, at, .. } => {
                            self.skipped.push((at, st.end().offset()));
                            fail
                        }
                        Up::Status(f) => f,
                    };
                    Some(self.fresh(f && (last || self.pipefail), sup, b.end().offset()))
                }
            },
            Cmd::WhileClause(w) => {
                if let Some(r) = self.list(&w.cond, true, true) {
                    let Up::Status(f) = r else { return Some(r) };
                    // while stops after a failure, until after a success
                    if f != w.until {
                        self.skip(&w.do_);
                    }
                    return Some(Up::Status(false));
                }
                Some(match self.list(&w.do_, sup, true)? {
                    Up::Status(_) => Up::Status(false),
                    e => e,
                })
            }
            Cmd::ForClause(f) => Some(match self.list(&f.do_, sup, true)? {
                Up::Status(_) => Up::Status(false),
                e => e,
            }),
            Cmd::CaseClause(cc) => {
                for item in &cc.items {
                    if let Some(r) = self.list(&item.stmts, sup, true) {
                        return Some(r);
                    }
                }
                // the case is the check: its branches are what it lets through
                if self.fail {
                    self.skipped.push((pos, cc.end().offset()));
                }
                Some(self.fresh(self.fail, sup, pos))
            }
            Cmd::FuncDecl(f) => {
                // the declaration runs nothing; the walk of the calls takes how the body ends (see `call_chain`)
                if self.func == Some(pos) {
                    let end = f.body.end().offset();
                    let body = [false, true].map(|sup| {
                        let outer = std::mem::take(&mut self.skipped);
                        let r = match self.stmt(&f.body, sup) {
                            Some(Up::Exit { fail, at, ret }) => {
                                self.skipped.push((at, end));
                                if ret { Up::Status(fail) } else { Up::Exit { fail, at, ret } }
                            }
                            Some(r) => r,
                            None => Up::Status(self.fail),
                        };
                        (r, std::mem::replace(&mut self.skipped, outer))
                    });
                    self.body = Some(body);
                } else {
                    self.stmt(&f.body, sup)?;
                }
                Some(Up::Status(false))
            }
            Cmd::TimeClause(t) => match &t.stmt {
                Some(s) if stmt_has(s, self.off) => self.stmt(s, sup),
                _ => Some(self.leaf(sup, pos)),
            },
            Cmd::CoprocClause(_) => Some(Up::Status(false)),
            Cmd::CallExpr(ce) => {
                let name = call_name(ce);
                if !matches!(name.as_str(), "[" | "test")
                    && let Some((stmts, end)) = subst_at(Node::CallExpr(ce), self.off)
                {
                    let f = self.subst(stmts, end);
                    // an assignment without a command has the status of its substitution; a command its own
                    return Some(if ce.args.is_empty() { self.fresh(f, sup, pos) } else { Up::Status(false) });
                }
                Some(self.leaf(sup, pos))
            }
            Cmd::DeclClause(d) => {
                if let Some((stmts, end)) = subst_at(Node::DeclClause(d), self.off) {
                    self.subst(stmts, end);
                    return Some(Up::Status(false)); // `local x=$(...)` has the status of `local`
                }
                Some(self.leaf(sup, pos))
            }
            _ => Some(self.leaf(sup, pos)),
        }
    }

    /// The substitution that holds the check, which runs without `set -e` (bash does not pass it on to a command
    /// substitution) and whose exit leaves only itself; its status. That of a process substitution (no statements
    /// here) is lost.
    fn subst(&mut self, stmts: &[Stmt], end: usize) -> bool {
        let errexit = std::mem::replace(&mut self.errexit, false);
        let r = self.list(stmts, false, false);
        self.errexit = errexit;
        match r {
            Some(Up::Exit { fail, at, .. }) => {
                self.skipped.push((at, end));
                fail
            }
            Some(Up::Status(f)) => f,
            None => false,
        }
    }

    fn if_clause(&mut self, i: &IfClause, sup: bool) -> Option<Up> {
        if let Some(r) = self.list(&i.cond, true, true) {
            let Up::Status(f) = r else { return Some(r) };
            if f {
                self.skip(&i.then);
                return Some(match &i.else_ {
                    Some(e) if e.cond.is_empty() => self.run_list(&e.then, sup, true),
                    _ => Up::Status(false), // no else, or an elif whose condition is not known
                });
            }
            if let Some(e) = &i.else_ {
                self.skipped.push((e.pos().offset(), e.end().offset()));
            }
            return Some(self.run_list(&i.then, sup, false));
        }
        if let Some(r) = self.list(&i.then, sup, true) {
            return Some(r);
        }
        self.if_clause(i.else_.as_deref()?, sup)
    }

    /// A statement that runs because of the outcome, as far as it surely ends: an `exit` or `return` (with a failure
    /// unless its status is 0; without one, with the status of the command before it, which failed when `prev`),
    /// `false`, and the lists, groups and `&&`/`||` of them. Anything else may succeed.
    fn run(&mut self, st: &Stmt, sup: bool, prev: bool) -> Up {
        if st.background || st.coprocess {
            return Up::Status(false);
        }
        let sup2 = sup || st.negated;
        let r = match &st.cmd {
            Some(Cmd::CallExpr(c)) => match call_name(c).as_str() {
                n @ ("exit" | "return") => Up::Exit {
                    fail: c.args.get(1).map_or(prev, |w| w.lit() != "0"),
                    at: c.pos().offset(),
                    ret: n == "return",
                },
                "false" => self.fresh(true, sup2, c.pos().offset()),
                _ => Up::Status(false),
            },
            Some(Cmd::Block(b)) => self.run_list(&b.stmts, sup2, prev),
            Some(Cmd::Subshell(b)) => match self.run_list(&b.stmts, sup2, prev) {
                Up::Exit { fail, .. } | Up::Status(fail) => self.fresh(fail, sup2, b.end().offset()),
            },
            Some(Cmd::BinaryCmd(b)) if matches!(b.op, BinCmdOperator::AndStmt | BinCmdOperator::OrStmt) => {
                let and = b.op == BinCmdOperator::AndStmt;
                match self.run(&b.x, true, prev) {
                    Up::Status(f) if f != and => self.run(&b.y, sup2, f),
                    r => r,
                }
            }
            _ => Up::Status(false),
        };
        match r {
            Up::Status(f) if st.negated => Up::Status(!f),
            r => r,
        }
    }

    /// [`Sim::run`] of each statement, after a command whose status is a failure when `prev`.
    fn run_list(&mut self, stmts: &[Stmt], sup: bool, prev: bool) -> Up {
        let mut last = Up::Status(prev);
        for s in stmts {
            let Up::Status(prev) = last else { return last };
            last = self.run(s, sup, prev);
        }
        last
    }
}

/// The outermost command or process substitution of the node that holds the offset: its statements and its end.
/// A process substitution is a job of its own, so it has none.
fn subst_at(n: Node<'_>, off: usize) -> Option<(&[Stmt], usize)> {
    let mut found: Option<(&[Stmt], usize)> = None;
    let mut done = false;
    walk(n, &mut |n| {
        let Some(n) = n else { return false };
        if done {
            return false;
        }
        let (pos, end) = (n.pos().offset(), n.end().offset());
        match n {
            Node::CmdSubst(CmdSubst { stmts, .. }) if has(pos, end, off) => {
                found = Some((stmts, end));
                done = true;
                false
            }
            Node::ProcSubst(_) if has(pos, end, off) => {
                found = Some((&[], end));
                done = true;
                false
            }
            _ => true,
        }
    });
    found
}
