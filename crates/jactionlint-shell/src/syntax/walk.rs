// Ported from syntax/walk.go of mvdan.cc/sh v3.14.1.
// Copyright (c) 2016, Daniel Martí <mvdan@mvdan.cc>. BSD-3-Clause, see LICENSE-mvdan-sh in this crate.

//! The traversal of the syntax tree.

use super::nodes::{ArithmExpr, Node, Stmt, Word};

/// Walk traverses a syntax tree in depth-first order: it calls `f(Some(node))`; if that returns true, it walks each
/// child of the node, then calls `f(None)`. The children come in the order of mvdan.cc/sh, which is not always the
/// order of the source: the name, value, index and array of an [`Assign`](super::Assign), for one.
pub fn walk<'a, F>(node: Node<'a>, f: &mut F)
where
    F: FnMut(Option<Node<'a>>) -> bool,
{
    if !f(Some(node)) {
        return;
    }
    match node {
        Node::File(n) => walk_stmts(&n.stmts, f),
        Node::Stmt(n) => {
            if let Some(cmd) = &n.cmd {
                walk(cmd.into(), f);
            }
            for r in &n.redirs {
                walk(Node::Redirect(r), f);
            }
        }
        Node::Assign(n) => {
            if let Some(name) = &n.name {
                walk(Node::Lit(name), f);
            }
            if let Some(v) = &n.value {
                walk(Node::Word(v), f);
            }
            if let Some(i) = &n.index {
                walk(i.into(), f);
            }
            if let Some(a) = &n.array {
                walk(Node::ArrayExpr(a), f);
            }
        }
        Node::Redirect(n) => {
            if let Some(l) = &n.n {
                walk(Node::Lit(l), f);
            }
            walk(Node::Word(&n.word), f);
            if let Some(h) = &n.hdoc {
                walk(Node::Word(h), f);
            }
        }
        Node::CallExpr(n) => {
            for a in &n.assigns {
                walk(Node::Assign(a), f);
            }
            walk_words(&n.args, f);
        }
        Node::Subshell(n) => walk_stmts(&n.stmts, f),
        Node::Block(n) => walk_stmts(&n.stmts, f),
        Node::IfClause(n) => {
            walk_stmts(&n.cond, f);
            walk_stmts(&n.then, f);
            if let Some(e) = &n.else_ {
                walk(Node::IfClause(e), f);
            }
        }
        Node::WhileClause(n) => {
            walk_stmts(&n.cond, f);
            walk_stmts(&n.do_, f);
        }
        Node::ForClause(n) => {
            walk((&n.loop_).into(), f);
            walk_stmts(&n.do_, f);
        }
        Node::WordIter(n) => {
            walk(Node::Lit(&n.name), f);
            walk_words(&n.items, f);
        }
        Node::CStyleLoop(n) => {
            walk_arithm(n.init.as_ref(), f);
            walk_arithm(n.cond.as_ref(), f);
            walk_arithm(n.post.as_ref(), f);
        }
        Node::BinaryCmd(n) => {
            walk(Node::Stmt(&n.x), f);
            walk(Node::Stmt(&n.y), f);
        }
        Node::FuncDecl(n) => {
            if let Some(name) = &n.name {
                walk(Node::Lit(name), f);
            }
            walk(Node::Stmt(&n.body), f);
        }
        Node::Word(n) => {
            for p in &n.parts {
                walk(p.into(), f);
            }
        }
        Node::Lit(_) | Node::SglQuoted(_) => {}
        Node::DblQuoted(n) => {
            for p in &n.parts {
                walk(p.into(), f);
            }
        }
        Node::CmdSubst(n) => walk_stmts(&n.stmts, f),
        Node::ParamExp(n) => {
            if let Some(p) = &n.param {
                walk(Node::Lit(p), f);
            }
            walk_arithm(n.index.as_ref(), f);
            if let Some(s) = &n.slice {
                walk_arithm(s.offset.as_ref(), f);
                walk_arithm(s.length.as_ref(), f);
            }
            if let Some(r) = &n.repl {
                walk_word(r.orig.as_ref(), f);
                walk_word(r.with.as_ref(), f);
            }
            if let Some(e) = &n.exp {
                walk_word(e.word.as_ref(), f);
            }
        }
        Node::ArithmExp(n) => walk((&n.x).into(), f),
        Node::ArithmCmd(n) => walk((&n.x).into(), f),
        Node::BinaryArithm(n) => {
            walk((&n.x).into(), f);
            walk((&n.y).into(), f);
        }
        Node::BinaryTest(n) => {
            walk((&n.x).into(), f);
            walk((&n.y).into(), f);
        }
        Node::UnaryArithm(n) => walk((&n.x).into(), f),
        Node::UnaryTest(n) => walk((&n.x).into(), f),
        Node::ParenArithm(n) => walk((&n.x).into(), f),
        Node::ParenTest(n) => walk((&n.x).into(), f),
        Node::CaseClause(n) => {
            walk(Node::Word(&n.word), f);
            for i in &n.items {
                walk(Node::CaseItem(i), f);
            }
        }
        Node::CaseItem(n) => {
            walk_words(&n.patterns, f);
            walk_stmts(&n.stmts, f);
        }
        Node::TestClause(n) => walk((&n.x).into(), f),
        Node::DeclClause(n) => {
            for a in &n.args {
                walk(Node::Assign(a), f);
            }
        }
        Node::ArrayExpr(n) => {
            for e in &n.elems {
                walk(Node::ArrayElem(e), f);
            }
        }
        Node::ArrayElem(n) => {
            walk_arithm(n.index.as_ref(), f);
            walk_word(n.value.as_ref(), f);
        }
        Node::ExtGlob(n) => walk(Node::Lit(&n.pattern), f),
        Node::ProcSubst(n) => walk_stmts(&n.stmts, f),
        Node::TimeClause(n) => {
            if let Some(s) = &n.stmt {
                walk(Node::Stmt(s), f);
            }
        }
        Node::CoprocClause(n) => {
            walk_word(n.name.as_ref(), f);
            walk(Node::Stmt(&n.stmt), f);
        }
        Node::LetClause(n) => {
            for x in &n.exprs {
                walk(x.into(), f);
            }
        }
    }
    f(None);
}

fn walk_stmts<'a, F>(stmts: &'a [Stmt], f: &mut F)
where
    F: FnMut(Option<Node<'a>>) -> bool,
{
    for s in stmts {
        walk(Node::Stmt(s), f);
    }
}

fn walk_words<'a, F>(words: &'a [Word], f: &mut F)
where
    F: FnMut(Option<Node<'a>>) -> bool,
{
    for w in words {
        walk(Node::Word(w), f);
    }
}

fn walk_word<'a, F>(word: Option<&'a Word>, f: &mut F)
where
    F: FnMut(Option<Node<'a>>) -> bool,
{
    if let Some(w) = word {
        walk(Node::Word(w), f);
    }
}

fn walk_arithm<'a, F>(x: Option<&'a ArithmExpr>, f: &mut F)
where
    F: FnMut(Option<Node<'a>>) -> bool,
{
    if let Some(x) = x {
        walk(x.into(), f);
    }
}

/// Preorder: every node of the tree, in the order of [`walk`].
pub fn preorder(node: Node<'_>) -> Vec<Node<'_>> {
    let mut nodes = Vec::new();
    walk(node, &mut |n| {
        if let Some(n) = n {
            nodes.push(n);
        }
        true
    });
    nodes
}
