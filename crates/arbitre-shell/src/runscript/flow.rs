//! flow.go: the facts about the order and the conditions of execution that a data-flow over the script needs.
//!
//! The rest of the module lists commands and assignments in source order without their surroundings; here the
//! builder adds
//!
//! - `cond` on assignments and commands that may not run, or may not run in the shell that holds the variables: the
//!   branches of if and case, loops, the right operand of && and ||, functions, subshells, substitutions, pipelines
//!   and background jobs;
//! - [`Guard`]s: tests at the top level of the script after which the script only goes on when a variable has a
//!   checked shape;
//! - [`ForVar`]s: the variable of a for loop.

use std::collections::HashSet;

use super::builder::Builder;
use super::{Loc, Word};
use crate::syntax::{
    self, BinCmdOperator, BinTestOperator, CaseClause, CaseOperator, File, IfClause, Loop, Node, Stmt, TestExpr,
    UnTestOperator, WordPart, walk,
};

/// A statement at the top level of the script which ends the script unless `var` has the shape that the test
/// demands. After it the variable matches `regex` (an extended regular expression, from `[[ v =~ re ]]`) or is one
/// of `literals` (from `[[ v == lit ]]` or a `case` whose other branches leave).
///
/// A guard is only recorded when the proof is complete: the test is on exactly one variable, the failing outcome
/// leaves the script with `exit` or `return` in the same list (or, for a bare `[[ ]]`, the default `-e` of the shell
/// does it), and the polarity is right (`[[ ! v =~ re ]] || exit` is not a guard).
#[derive(Clone, Debug, Default)]
pub struct Guard {
    pub loc: Loc,
    pub var: String,
    pub regex: String,
    pub literals: Vec<String>,
    /// Whether the guard is a test on its own, which stops the script only when errexit is on (the shell of the step
    /// runs with -e, or the script ran `set -e` before it).
    pub bare: bool,
    /// The offset where the proof ends, 0 for the end of the script. A guard inside a branch of an `if` holds for the
    /// rest of that branch only.
    pub scope_end: usize,
}

/// An `if` (with an `else`) or a `case` (with a `*` branch) at the top level of the script that, on every path
/// through it, either assigns the variable (`=`, not `+=`) in an unconditional statement of the branch or leaves the
/// script. After it the variable has been set by one of the assignments inside, whichever branch ran.
#[derive(Clone, Debug, Default)]
pub struct Total {
    pub loc: Loc,
    pub name: String,
}

/// The variable of a `for NAME in ITEMS` loop.
#[derive(Clone, Debug, Default)]
pub struct ForVar {
    pub loc: Loc,
    pub name: String,
    pub items: Vec<Word>,
}

type Span = (usize, usize);

/// What a `[[ ]]` on one variable says. holds is the outcome of the test when the value has the shape.
struct TestShape {
    name: String,
    regex: String,
    literals: Vec<String>,
    holds: bool,
}

impl<'f> Builder<'_, 'f> {
    fn span_of(&self, n: Node<'_>) -> Span {
        (self.off(n.pos()), self.off_end(n.end()))
    }

    fn stmts_span(&self, list: &[Stmt]) -> Option<Span> {
        Some((self.off(list.first()?.pos()), self.off_end(list.last()?.end())))
    }

    /// flow computes cond, guards and for_vars.
    pub(super) fn flow(&mut self, f: &'f File) {
        let mut conds: Vec<Span> = Vec::new();
        let mut for_vars = Vec::new();
        walk(Node::File(f), &mut |n| {
            match n {
                Some(Node::IfClause(n)) => {
                    conds.extend(self.stmts_span(&n.then));
                    if let Some(e) = &n.else_ {
                        conds.push(self.span_of(Node::IfClause(e)));
                    }
                }
                Some(n @ Node::WhileClause(_)) => conds.push(self.span_of(n)),
                Some(Node::ForClause(n)) => {
                    conds.push(self.span_of(Node::ForClause(n)));
                    if let Loop::WordIter(it) = &n.loop_ {
                        for_vars.push(ForVar {
                            loc: self.s.loc(self.off(n.pos()), self.off_end(n.end())),
                            name: it.name.value.clone(),
                            items: it.items.iter().map(|w| self.word(w)).collect(),
                        });
                    }
                }
                Some(Node::CaseClause(n)) => {
                    for it in &n.items {
                        conds.extend(self.stmts_span(&it.stmts));
                    }
                }
                Some(Node::BinaryCmd(n)) => match n.op {
                    BinCmdOperator::AndStmt | BinCmdOperator::OrStmt => conds.push(self.span_of(Node::Stmt(&n.y))),
                    BinCmdOperator::Pipe | BinCmdOperator::PipeAll => conds.push(self.span_of(Node::BinaryCmd(n))),
                },
                Some(Node::FuncDecl(n)) => conds.push(self.span_of(Node::Stmt(&n.body))),
                Some(n @ (Node::Subshell(_) | Node::CmdSubst(_) | Node::ProcSubst(_))) => conds.push(self.span_of(n)),
                Some(Node::Stmt(n)) if n.background || n.coprocess => conds.push(self.span_of(Node::Stmt(n))),
                _ => {}
            }
            true
        });
        self.s.for_vars.extend(for_vars);
        let is_in = |off: usize| conds.iter().any(|&(from, to)| off >= from && off < to);
        for a in &mut self.s.assignments {
            a.cond = is_in(a.loc.offset);
        }
        for c in &mut self.s.commands {
            // the constructs nest, so the one that ends first is the innermost
            let end =
                conds.iter().filter(|&&(from, to)| c.loc.offset >= from && c.loc.offset < to).map(|&(_, to)| to).min();
            c.cond = end.is_some();
            c.cond_end = end.unwrap_or(0);
        }
        self.guards(f);
        self.totals(f);
    }

    /// totals records the branch constructs at the top level that set a variable on every path.
    fn totals(&mut self, f: &File) {
        for st in &f.stmts {
            if st.background || st.negated {
                continue;
            }
            if !matches!(st.cmd, Some(syntax::Command::IfClause(_) | syntax::Command::CaseClause(_))) {
                continue;
            }
            let mut names = Vec::new();
            walk(Node::Stmt(st), &mut |n| {
                if let Some(Node::Assign(a)) = n
                    && let Some(name) = &a.name
                    && !a.append
                    && a.array.is_none()
                {
                    names.push(name.value.clone());
                }
                true
            });
            let mut seen = HashSet::new();
            for name in names {
                if !seen.contains(&name) && self.defines(st, &name) {
                    let total =
                        Total { loc: self.s.loc(self.off(st.pos()), self.off_end(st.end())), name: name.clone() };
                    self.s.totals.push(total);
                }
                seen.insert(name);
            }
        }
    }

    /// defines reports whether the statement sets the variable on every path or leaves the script.
    fn defines(&self, st: &Stmt, name: &str) -> bool {
        if st.background || st.negated {
            return false;
        }
        match &st.cmd {
            Some(syntax::Command::CallExpr(c)) => {
                if c.args.is_empty() {
                    return c
                        .assigns
                        .iter()
                        .any(|a| a.name.as_ref().is_some_and(|n| n.value == name) && !a.append && a.array.is_none());
                }
                self.leaves(std::slice::from_ref(st))
            }
            Some(syntax::Command::Block(c)) => self.defines_list(&c.stmts, name),
            Some(syntax::Command::IfClause(c)) => {
                self.defines_list(&c.then, name) && c.else_.as_ref().is_some_and(|e| self.defines_else(e, name))
            }
            Some(syntax::Command::CaseClause(c)) => {
                let mut star = false;
                for it in &c.items {
                    if it.op != CaseOperator::Break || !self.defines_list(&it.stmts, name) {
                        return false;
                    }
                    for p in &it.patterns {
                        if self.src(self.off(p.pos()), self.off_end(p.end())) == "*" {
                            star = true;
                        }
                    }
                }
                star && !c.items.is_empty()
            }
            _ => false,
        }
    }

    fn defines_else(&self, e: &IfClause, name: &str) -> bool {
        if e.cond.is_empty() {
            // else
            return self.defines_list(&e.then, name);
        }
        self.defines_list(&e.then, name) && e.else_.as_ref().is_some_and(|e| self.defines_else(e, name))
    }

    fn defines_list(&self, list: &[Stmt], name: &str) -> bool {
        list.iter().any(|st| self.defines(st, name))
    }

    /// leaves reports whether a list of statements ends the script by one of its own statements: `exit`, `return`.
    fn leaves(&self, list: &[Stmt]) -> bool {
        for st in list {
            if st.background {
                continue;
            }
            match &st.cmd {
                Some(syntax::Command::CallExpr(c)) => {
                    if let Some(first) = c.args.first() {
                        let v = self.word(first);
                        if !v.dynamic() && (v.value == "exit" || v.value == "return") {
                            return true;
                        }
                    }
                }
                Some(syntax::Command::Block(c)) if self.leaves(&c.stmts) => return true,
                _ => {}
            }
        }
        false
    }

    /// testOf reads a `[[ ]]` statement: one test on a plain variable, optionally negated.
    fn test_of(&self, st: &Stmt) -> Option<TestShape> {
        let Some(syntax::Command::TestClause(tc)) = &st.cmd else {
            return None;
        };
        if st.background {
            return None;
        }
        let mut holds = !st.negated;
        let mut x = &tc.x;
        loop {
            match x {
                TestExpr::ParenTest(t) => x = &t.x,
                TestExpr::UnaryTest(t) => {
                    if t.op != UnTestOperator::TsNot {
                        return None;
                    }
                    holds = !holds;
                    x = &t.x;
                }
                _ => break,
            }
        }
        let TestExpr::BinaryTest(bt) = x else {
            return None;
        };
        let (TestExpr::Word(l), TestExpr::Word(r)) = (&bt.x, &bt.y) else {
            return None;
        };
        let name = self.word(l).var()?.to_string();
        let mut sh = TestShape { name, regex: String::new(), literals: Vec::new(), holds: false };
        match bt.op {
            BinTestOperator::TsReMatch => {
                if !all_lit(r) {
                    return None; // a quoted pattern is a plain string there, not a regular expression
                }
                sh.regex = self.src(self.off(r.pos()), self.off_end(r.end()));
                sh.holds = holds;
            }
            BinTestOperator::TsMatch | BinTestOperator::TsMatchShort | BinTestOperator::TsNoMatch => {
                sh.literals = vec![self.literal_word(r)?];
                sh.holds = holds;
                if bt.op == BinTestOperator::TsNoMatch {
                    sh.holds = !holds;
                }
            }
            _ => return None,
        }
        Some(sh)
    }

    /// literalWord returns the value of a word that is a constant string and, if unquoted, has no glob character.
    fn literal_word(&self, w: &syntax::Word) -> Option<String> {
        let cw = self.word(w);
        if cw.dynamic() || cw.glob {
            return None;
        }
        Some(cw.value)
    }

    fn guard(&self, st: &Stmt, sh: TestShape, scope_end: usize) -> super::Guard {
        let bare = matches!(st.cmd, Some(syntax::Command::TestClause(_)));
        Guard {
            loc: self.s.loc(self.off(st.pos()), self.off_end(st.end())),
            var: sh.name,
            regex: sh.regex,
            literals: sh.literals,
            bare,
            scope_end,
        }
    }

    /// guards records the guards of the statements at the top level of the script.
    fn guards(&mut self, f: &File) {
        let errexit = !self.s.source.contains("set +e") && !self.s.source.contains("set +o errexit");
        let mut out = Vec::new();
        self.guard_list(&f.stmts, 0, errexit, &mut out);
        self.s.guards.extend(out);
    }

    /// The `list` of guards: the guards of the statements of a list whose proof ends at scope_end.
    fn guard_list(&self, stmts: &[Stmt], scope_end: usize, errexit: bool, out: &mut Vec<Guard>) {
        for st in stmts {
            if st.background {
                continue;
            }
            match &st.cmd {
                Some(syntax::Command::TestClause(_)) => {
                    // a bare test fails the script under -e: going on means the test held. Inside a branch the errexit
                    // of the `if` may be suspended by its context, so only the top level counts
                    if let Some(sh) = self.test_of(st)
                        && errexit
                        && sh.holds
                        && scope_end == 0
                    {
                        out.push(self.guard(st, sh, scope_end));
                    }
                }
                Some(syntax::Command::BinaryCmd(c)) => {
                    if st.negated || (c.op != BinCmdOperator::OrStmt && c.op != BinCmdOperator::AndStmt) {
                        continue;
                    }
                    let Some(sh) = self.test_of(&c.x) else {
                        continue;
                    };
                    if !self.leaves(std::slice::from_ref(&c.y)) {
                        continue;
                    }
                    // `T || exit` goes on when T held, `T && exit` when it did not
                    if (c.op == BinCmdOperator::OrStmt) == sh.holds {
                        out.push(self.guard(st, sh, scope_end));
                    }
                }
                Some(syntax::Command::IfClause(c)) => {
                    if st.negated {
                        continue;
                    }
                    // the guards inside the bodies of an if: a guard there holds up to the end of its body
                    let mut e = Some(&**c);
                    while let Some(b) = e {
                        if let Some(end) = self.stmts_span(&b.then) {
                            self.guard_list(&b.then, end.1, errexit, out);
                        }
                        e = b.else_.as_deref();
                    }
                    if c.cond.len() != 1 {
                        continue;
                    }
                    let Some(sh) = self.test_of(&c.cond[0]) else {
                        continue;
                    };
                    let then_leaves = self.leaves(&c.then);
                    match &c.else_ {
                        None if then_leaves => {
                            // the body runs when the test held, going on means it did not
                            if !sh.holds {
                                out.push(self.guard(st, sh, scope_end));
                            }
                        }
                        Some(e)
                            if e.cond.is_empty()
                                && !e.then_pos.is_valid()
                                && !then_leaves
                                && self.leaves(&e.then)
                                && sh.holds =>
                        {
                            out.push(self.guard(st, sh, scope_end));
                        }
                        _ => {}
                    }
                }
                Some(syntax::Command::CaseClause(c)) => {
                    if let Some(mut g) = self.case_guard(st, c) {
                        g.scope_end = scope_end;
                        out.push(g);
                    }
                }
                _ => {}
            }
        }
    }

    /// caseGuard reads `case "$v" in a|b) ;; *) exit 1 ;; esac`: the last branch is `*` and leaves, and every other
    /// branch has only constant patterns.
    fn case_guard(&self, st: &Stmt, c: &CaseClause) -> Option<Guard> {
        let name = self.word(&c.word).var()?.to_string();
        if c.items.len() < 2 {
            return None;
        }
        let mut lits = Vec::new();
        for (i, it) in c.items.iter().enumerate() {
            if it.op != CaseOperator::Break {
                return None;
            }
            if i == c.items.len() - 1 {
                let [p] = it.patterns.as_slice() else {
                    return None;
                };
                if self.src(self.off(p.pos()), self.off_end(p.end())) != "*" || !self.leaves(&it.stmts) {
                    return None;
                }
                continue;
            }
            if self.leaves(&it.stmts) {
                continue;
            }
            for p in &it.patterns {
                lits.push(self.literal_word(p)?);
            }
        }
        if lits.is_empty() {
            return None;
        }
        Some(Guard {
            loc: self.s.loc(self.off(st.pos()), self.off_end(st.end())),
            var: name,
            literals: lits,
            ..Default::default()
        })
    }
}

fn all_lit(w: &syntax::Word) -> bool {
    !w.parts.is_empty() && w.parts.iter().all(|p| matches!(p, WordPart::Lit(_)))
}
