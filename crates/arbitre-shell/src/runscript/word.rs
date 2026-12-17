//! word.go: the words of the script.

use std::fmt;

use super::Loc;
use super::builder::Builder;
use crate::syntax::{self, Node, WordPart, walk};

/// One shell word: a command name, an argument or a redirect target.
#[derive(Clone, Debug, Default)]
pub struct Word {
    pub loc: Loc,
    /// The word as written in the script.
    pub raw: String,
    /// The word with quotes and backslashes removed. Expansions are kept as written (`$FOO`, `${FOO:-x}`, `$(cmd)`)
    /// and `${{ }}` expressions are restored as written, so a word is never "half replaced":
    /// `--version=${{ matrix.v }}` has that exact value.
    pub value: String,
    /// The inner texts of the `${{ }}` expressions in the word, in order.
    pub exprs: Vec<String>,
    /// The names of the shell parameters expanded in the word, in order (`$A`, `${B:-x}`, `"$C"`).
    pub vars: Vec<String>,
    /// Whether any part of the word is quoted.
    pub quoted: bool,
    /// Whether an unquoted part may expand to several files or to the home directory (`*`, `?`, `[`, `~`).
    pub glob: bool,
    /// Whether the word contains a command substitution, process substitution or arithmetic expansion.
    pub subst: bool,
    /// Whether the word starts with a process substitution (`<(cmd)`).
    pub proc_subst: bool,
    /// The commands inside command and process substitutions of the word, at any depth: indexes of
    /// [`Script::commands`](super::Script::commands).
    pub subs: Vec<usize>,

    pub(super) plain_var: String,
    /// The whole word is exactly one `${{ }}` expression.
    pub(super) whole: bool,
}

impl Word {
    /// HasExpr: whether the word contains a `${{ }}` expression.
    pub fn has_expr(&self) -> bool {
        !self.exprs.is_empty()
    }

    /// Literal: whether the word is a constant: no expression, no expansion, no glob.
    pub fn literal(&self) -> bool {
        self.exprs.is_empty()
            && self.vars.is_empty()
            && !self.subst
            && !self.glob
            && self.plain_var.is_empty()
            && !self.raw.contains('$')
    }

    /// Dynamic: whether the value is not known statically (expression, variable or substitution).
    pub fn dynamic(&self) -> bool {
        !self.exprs.is_empty() || !self.vars.is_empty() || self.subst || self.raw.contains('$')
    }

    /// Var: the name of the parameter if the word is exactly one plain parameter expansion: `$NAME`, `${NAME}` and
    /// their double quoted forms. It is None for everything else: `$NAME_x` is the parameter NAME_x, `${NAME:-x}`
    /// and `$NAME/y` are not plain.
    pub fn var(&self) -> Option<&str> {
        (!self.plain_var.is_empty()).then_some(self.plain_var.as_str())
    }

    /// IsExpr: whether the whole word is a single `${{ }}` expression (and nothing else).
    pub fn is_expr(&self) -> bool {
        self.whole
    }
}

impl fmt::Display for Word {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(&self.value)
    }
}

impl Builder<'_, '_> {
    /// word converts a syntax word.
    pub(super) fn word(&self, w: &syntax::Word) -> Word {
        let (start, end) = (self.off(w.pos()), self.off_end(w.end()));
        let mut out = Word { loc: self.s.loc(start, end), raw: self.src(start, end), ..Default::default() };
        out.whole = self.s.expr_spans.get(&start) == Some(&end);
        let mut sb = String::new();
        self.parts(&mut out, &w.parts, false, &mut sb);
        let (value, mut exprs) = self.s.restore(&sb);
        // Expansions (${A:-${{ x }}}, $(...), <(...), $((...))) are copied from the source, so their expressions are
        // not placeholders for restore to find. The expressions inside the word's span are the complete list.
        let all = self.exprs_in(start, end);
        if all.len() > exprs.len() {
            exprs = all;
        }
        out.value = value;
        out.exprs = exprs;
        if w.parts.len() == 1 {
            match &w.parts[0] {
                WordPart::CmdSubst(_) => out.subst = true,
                WordPart::ProcSubst(_) => {
                    out.subst = true;
                    out.proc_subst = true;
                }
                _ => {}
            }
        }
        out.plain_var = plain_var(w);
        out
    }

    /// parts renders the parts of a word into sb (placeholders still in place) and records its properties.
    fn parts(&self, w: &mut Word, parts: &[WordPart], in_dq: bool, sb: &mut String) {
        for part in parts {
            match part {
                WordPart::Lit(p) => {
                    if !in_dq && p.value.contains(['*', '?', '[']) {
                        w.glob = true;
                    }
                    if !in_dq && p.value.starts_with('~') && sb.is_empty() {
                        w.glob = true;
                    }
                    sb.push_str(&unescape(&p.value, in_dq));
                }
                WordPart::SglQuoted(p) => {
                    w.quoted = true;
                    sb.push_str(&p.value);
                }
                WordPart::DblQuoted(p) => {
                    w.quoted = true;
                    self.parts(w, &p.parts, true, sb);
                }
                WordPart::ParamExp(p) => {
                    if let Some(param) = &p.param {
                        w.vars.push(param.value.clone());
                    }
                    sb.push_str(&self.src(self.off(p.pos()), self.off_end(p.end())));
                    // nested expansions: ${A:-$(cmd)}
                    collect_subs(w, Node::ParamExp(p));
                }
                WordPart::CmdSubst(_) | WordPart::ProcSubst(_) | WordPart::ArithmExp(_) => {
                    w.subst = true;
                    sb.push_str(&self.src(self.off(part.pos()), self.off_end(part.end())));
                }
                WordPart::ExtGlob(_) => {
                    // extended globs, brace expansions, ...
                    sb.push_str(&self.src(self.off(part.pos()), self.off_end(part.end())));
                    w.glob = true;
                }
            }
        }
    }
}

fn plain_var(w: &syntax::Word) -> String {
    let mut parts = w.parts.as_slice();
    if let [WordPart::DblQuoted(dq)] = parts {
        parts = &dq.parts;
    }
    let [WordPart::ParamExp(p)] = parts else {
        return String::new();
    };
    // Width (mksh) and Flags (zsh) of v2 do not exist in the bash variant
    match &p.param {
        Some(param)
            if !p.excl
                && !p.length
                && p.index.is_none()
                && p.slice.is_none()
                && p.repl.is_none()
                && p.exp.is_none() =>
        {
            param.value.clone()
        }
        _ => String::new(),
    }
}

fn collect_subs(w: &mut Word, n: Node<'_>) {
    walk(n, &mut |n| {
        if matches!(n, Some(Node::CmdSubst(_) | Node::ProcSubst(_) | Node::ArithmExp(_))) {
            w.subst = true;
        }
        true
    });
}

/// unescape removes backslashes. Inside double quotes only \$ \` \" \\ and a line continuation are escapes.
fn unescape(s: &str, in_dq: bool) -> String {
    if !s.contains('\\') {
        return s.to_string();
    }
    let b = s.as_bytes();
    let mut out = Vec::with_capacity(b.len());
    let mut i = 0;
    while i < b.len() {
        if b[i] == b'\\' && i + 1 < b.len() {
            let n = b[i + 1];
            if n == b'\n' {
                i += 2;
                continue;
            }
            if !in_dq || n == b'$' || n == b'`' || n == b'"' || n == b'\\' {
                out.push(n);
                i += 2;
                continue;
            }
        }
        out.push(b[i]);
        i += 1;
    }
    super::bytes_to_string(out)
}
