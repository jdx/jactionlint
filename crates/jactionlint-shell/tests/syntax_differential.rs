//! Differential test of the shell parser against mvdan.cc/sh, whose output is in tests/data: TestRustShellAST in
//! rust_shell_ast_test.go parses each script with mvdan's parser and writes the script and a dump of the tree (or
//! of the error). This test parses the same scripts and makes the same dump, which must be identical.
//!
//! Regenerate the fixtures with `JACTIONLINT_UPDATE_RUST_SHELL=1 go test -run TestRustShellAST` at the root of the
//! repository. To compare every script of the corpus instead of the committed sample:
//!
//! ```text
//! JACTIONLINT_RUST_SHELL_FULL=/tmp/shell-full.txt go test -run TestRustShellAST
//! JACTIONLINT_RUST_SHELL_FULL=/tmp/shell-full.txt cargo test -p jactionlint-shell --test syntax_differential
//! ```

use std::fmt::Write as _;
use std::path::Path;

use jactionlint_core::gofmt::go_quote;
use jactionlint_shell::syntax::*;

/// A script of a fixture and the dump of mvdan.cc/sh.
struct Case {
    name: String,
    script: String,
    want: String,
}

/// Reads a fixture: "=== <name> <length in bytes>", the script, "---" and the dump.
fn read_cases(text: &str) -> Vec<Case> {
    let mut cases = Vec::new();
    let mut rest = text;
    while !rest.is_empty() {
        let header_end = rest.find('\n').expect("header line");
        let header = rest[..header_end].strip_prefix("=== ").expect("=== header");
        let (name, len) = header.rsplit_once(' ').expect("name and length");
        let len: usize = len.parse().expect("length");
        let body = &rest[header_end + 1..];
        let script = &body[..len];
        let after = body[len..].strip_prefix("\n---\n").expect("--- after the script");
        let end = after.find("\n=== ").map_or(after.len(), |i| i + 1);
        cases.push(Case { name: name.to_string(), script: script.to_string(), want: after[..end].to_string() });
        rest = &after[end..];
    }
    cases
}

fn pos(p: Pos) -> String {
    format!("{}:{}:{}", p.offset(), p.line(), p.col())
}

/// The dump of rustShellDump in rust_shell_ast_test.go.
fn dump(script: &str) -> String {
    let mut out = String::new();
    match parse(script) {
        Err(Error::Parse(e)) => {
            writeln!(out, "error ParseError {} incomplete={} {}", pos(e.pos), e.incomplete, go_quote(&e.text)).unwrap()
        }
        Err(e @ Error::Lang(_)) => {
            writeln!(out, "error LangError {} {}", pos(e.pos()), go_quote(&e.to_string())).unwrap()
        }
        Ok(f) => {
            let mut d = Dumper { out: &mut out, depth: 0 };
            d.file(&f);
            out.push_str("walk:");
            walk(Node::File(&f), &mut |n| {
                match n {
                    None => out.push_str(" ."),
                    Some(n) => {
                        out.push(' ');
                        out.push_str(n.kind());
                    }
                }
                true
            });
            out.push('\n');
        }
    }
    out
}

/// Writes the nodes as rustShellDumpNode does: a line with the type, Pos and End and the fields of scalar types
/// which are not zero, in the order of the Go struct, then the children, labelled with the Go name of the field.
struct Dumper<'a> {
    out: &'a mut String,
    depth: usize,
}

/// One line of the dump, built field by field.
struct Line {
    text: String,
}

impl Line {
    fn pos(mut self, name: &str, p: Pos) -> Self {
        if p != Pos::default() {
            write!(self.text, " {name}={}", pos(p)).unwrap();
        }
        self
    }
    fn flag(mut self, name: &str, b: bool) -> Self {
        if b {
            write!(self.text, " {name}").unwrap();
        }
        self
    }
    fn str(mut self, name: &str, s: &str) -> Self {
        if !s.is_empty() {
            write!(self.text, " {name}={}", go_quote(s)).unwrap();
        }
        self
    }
    fn op(mut self, name: &str, op: impl std::fmt::Display) -> Self {
        write!(self.text, " {name}={op}").unwrap();
        self
    }
}

impl Dumper<'_> {
    fn line(&self, label: &str, kind: &str, node: Option<Node<'_>>) -> Line {
        let mut text = "  ".repeat(self.depth);
        if !label.is_empty() {
            write!(text, "{label}: ").unwrap();
        }
        text.push_str(kind);
        if let Some(n) = node {
            write!(text, " @{}-{}", pos(n.pos()), pos(n.end())).unwrap();
        }
        Line { text }
    }

    fn emit(&mut self, line: Line) {
        self.out.push_str(&line.text);
        self.out.push('\n');
    }

    fn child(&mut self, f: impl FnOnce(&mut Self)) {
        self.depth += 1;
        f(self);
        self.depth -= 1;
    }

    fn file(&mut self, f: &File) {
        let l = self.line("", "File", Some(Node::File(f)));
        self.emit(l);
        self.child(|d| d.stmts("Stmts", &f.stmts));
    }

    fn stmts(&mut self, name: &str, stmts: &[Stmt]) {
        for (i, s) in stmts.iter().enumerate() {
            self.stmt(&format!("{name}[{i}]"), s);
        }
    }

    fn words(&mut self, name: &str, words: &[Word]) {
        for (i, w) in words.iter().enumerate() {
            self.word(&format!("{name}[{i}]"), w);
        }
    }

    fn stmt(&mut self, label: &str, s: &Stmt) {
        let l = self
            .line(label, "Stmt", Some(Node::Stmt(s)))
            .pos("Position", s.position)
            .pos("Semicolon", s.semicolon)
            .flag("Negated", s.negated)
            .flag("Background", s.background)
            .flag("Coprocess", s.coprocess);
        self.emit(l);
        self.child(|d| {
            if let Some(c) = &s.cmd {
                d.command("Cmd", c);
            }
            for (i, r) in s.redirs.iter().enumerate() {
                d.redirect(&format!("Redirs[{i}]"), r);
            }
        });
    }

    fn redirect(&mut self, label: &str, r: &Redirect) {
        let l = self.line(label, "Redirect", Some(Node::Redirect(r))).pos("OpPos", r.op_pos).op("Op", r.op);
        self.emit(l);
        self.child(|d| {
            if let Some(n) = &r.n {
                d.lit("N", n);
            }
            d.word("Word", &r.word);
            if let Some(h) = &r.hdoc {
                d.word("Hdoc", h);
            }
        });
    }

    fn assign(&mut self, label: &str, a: &Assign) {
        let l = self.line(label, "Assign", Some(Node::Assign(a))).flag("Append", a.append).flag("Naked", a.naked);
        self.emit(l);
        self.child(|d| {
            if let Some(n) = &a.name {
                d.lit("Name", n);
            }
            if let Some(x) = &a.index {
                d.arithm("Index", x);
            }
            if let Some(w) = &a.value {
                d.word("Value", w);
            }
            if let Some(arr) = &a.array {
                let l = d
                    .line("Array", "ArrayExpr", Some(Node::ArrayExpr(arr)))
                    .pos("Lparen", arr.lparen)
                    .pos("Rparen", arr.rparen);
                d.emit(l);
                d.child(|d| {
                    for (i, e) in arr.elems.iter().enumerate() {
                        let l = d.line(&format!("Elems[{i}]"), "ArrayElem", Some(Node::ArrayElem(e)));
                        d.emit(l);
                        d.child(|d| {
                            if let Some(x) = &e.index {
                                d.arithm("Index", x);
                            }
                            if let Some(w) = &e.value {
                                d.word("Value", w);
                            }
                        });
                    }
                });
            }
        });
    }

    fn command(&mut self, label: &str, c: &Command) {
        let node = Node::from(c);
        match c {
            Command::CallExpr(c) => {
                let l = self.line(label, "CallExpr", Some(node));
                self.emit(l);
                self.child(|d| {
                    for (i, a) in c.assigns.iter().enumerate() {
                        d.assign(&format!("Assigns[{i}]"), a);
                    }
                    d.words("Args", &c.args);
                });
            }
            Command::IfClause(c) => self.if_clause(label, c),
            Command::WhileClause(c) => {
                let l = self
                    .line(label, "WhileClause", Some(node))
                    .pos("WhilePos", c.while_pos)
                    .pos("DoPos", c.do_pos)
                    .pos("DonePos", c.done_pos)
                    .flag("Until", c.until);
                self.emit(l);
                self.child(|d| {
                    d.stmts("Cond", &c.cond);
                    d.stmts("Do", &c.do_);
                });
            }
            Command::ForClause(c) => {
                let l = self
                    .line(label, "ForClause", Some(node))
                    .pos("ForPos", c.for_pos)
                    .pos("DoPos", c.do_pos)
                    .pos("DonePos", c.done_pos)
                    .flag("Select", c.select)
                    .flag("Braces", c.braces);
                self.emit(l);
                self.child(|d| {
                    match &c.loop_ {
                        Loop::WordIter(w) => {
                            let l = d.line("Loop", "WordIter", Some(Node::WordIter(w))).pos("InPos", w.in_pos);
                            d.emit(l);
                            d.child(|d| {
                                d.lit("Name", &w.name);
                                d.words("Items", &w.items);
                            });
                        }
                        Loop::CStyleLoop(cl) => {
                            let l = d
                                .line("Loop", "CStyleLoop", Some(Node::CStyleLoop(cl)))
                                .pos("Lparen", cl.lparen)
                                .pos("Rparen", cl.rparen);
                            d.emit(l);
                            d.child(|d| {
                                for (name, x) in [("Init", &cl.init), ("Cond", &cl.cond), ("Post", &cl.post)] {
                                    if let Some(x) = x {
                                        d.arithm(name, x);
                                    }
                                }
                            });
                        }
                    }
                    d.stmts("Do", &c.do_);
                });
            }
            Command::CaseClause(c) => {
                let l =
                    self.line(label, "CaseClause", Some(node)).pos("Case", c.case).pos("In", c.in_).pos("Esac", c.esac);
                self.emit(l);
                self.child(|d| {
                    d.word("Word", &c.word);
                    for (i, item) in c.items.iter().enumerate() {
                        let l = d
                            .line(&format!("Items[{i}]"), "CaseItem", Some(Node::CaseItem(item)))
                            .op("Op", item.op)
                            .pos("OpPos", item.op_pos);
                        d.emit(l);
                        d.child(|d| {
                            d.words("Patterns", &item.patterns);
                            d.stmts("Stmts", &item.stmts);
                        });
                    }
                });
            }
            Command::Block(b) => {
                let l = self.line(label, "Block", Some(node)).pos("Lbrace", b.lbrace).pos("Rbrace", b.rbrace);
                self.emit(l);
                self.child(|d| d.stmts("Stmts", &b.stmts));
            }
            Command::Subshell(s) => {
                let l = self.line(label, "Subshell", Some(node)).pos("Lparen", s.lparen).pos("Rparen", s.rparen);
                self.emit(l);
                self.child(|d| d.stmts("Stmts", &s.stmts));
            }
            Command::BinaryCmd(b) => {
                let l = self.line(label, "BinaryCmd", Some(node)).pos("OpPos", b.op_pos).op("Op", b.op);
                self.emit(l);
                self.child(|d| {
                    d.stmt("X", &b.x);
                    d.stmt("Y", &b.y);
                });
            }
            Command::FuncDecl(f) => {
                let l = self
                    .line(label, "FuncDecl", Some(node))
                    .pos("Position", f.position)
                    .flag("RsrvWord", f.rsrv_word)
                    .flag("Parens", f.parens);
                self.emit(l);
                self.child(|d| {
                    if let Some(n) = &f.name {
                        d.lit("Name", n);
                    }
                    d.stmt("Body", &f.body);
                });
            }
            Command::ArithmCmd(a) => {
                let l = self.line(label, "ArithmCmd", Some(node)).pos("Left", a.left).pos("Right", a.right);
                self.emit(l);
                self.child(|d| d.arithm("X", &a.x));
            }
            Command::TestClause(t) => {
                let l = self.line(label, "TestClause", Some(node)).pos("Left", t.left).pos("Right", t.right);
                self.emit(l);
                self.child(|d| d.test("X", &t.x));
            }
            Command::DeclClause(c) => {
                let l = self.line(label, "DeclClause", Some(node));
                self.emit(l);
                self.child(|d| {
                    d.lit("Variant", &c.variant);
                    for (i, a) in c.args.iter().enumerate() {
                        d.assign(&format!("Args[{i}]"), a);
                    }
                });
            }
            Command::LetClause(c) => {
                let l = self.line(label, "LetClause", Some(node)).pos("Let", c.let_);
                self.emit(l);
                self.child(|d| {
                    for (i, x) in c.exprs.iter().enumerate() {
                        d.arithm(&format!("Exprs[{i}]"), x);
                    }
                });
            }
            Command::TimeClause(c) => {
                let l =
                    self.line(label, "TimeClause", Some(node)).pos("Time", c.time).flag("PosixFormat", c.posix_format);
                self.emit(l);
                self.child(|d| {
                    if let Some(s) = &c.stmt {
                        d.stmt("Stmt", s);
                    }
                });
            }
            Command::CoprocClause(c) => {
                let l = self.line(label, "CoprocClause", Some(node)).pos("Coproc", c.coproc);
                self.emit(l);
                self.child(|d| {
                    if let Some(w) = &c.name {
                        d.word("Name", w);
                    }
                    d.stmt("Stmt", &c.stmt);
                });
            }
        }
    }

    fn if_clause(&mut self, label: &str, c: &IfClause) {
        let l = self
            .line(label, "IfClause", Some(Node::IfClause(c)))
            .pos("Position", c.position)
            .pos("ThenPos", c.then_pos)
            .pos("FiPos", c.fi_pos);
        self.emit(l);
        self.child(|d| {
            d.stmts("Cond", &c.cond);
            d.stmts("Then", &c.then);
            if let Some(e) = &c.else_ {
                d.if_clause("Else", e);
            }
        });
    }

    fn lit(&mut self, label: &str, l: &Lit) {
        let line = self
            .line(label, "Lit", Some(Node::Lit(l)))
            .pos("ValuePos", l.value_pos)
            .pos("ValueEnd", l.value_end)
            .str("Value", &l.value);
        self.emit(line);
    }

    fn word(&mut self, label: &str, w: &Word) {
        let l = self.line(label, "Word", Some(Node::Word(w)));
        self.emit(l);
        self.child(|d| d.parts(&w.parts));
    }

    fn parts(&mut self, parts: &[WordPart]) {
        for (i, p) in parts.iter().enumerate() {
            self.word_part(&format!("Parts[{i}]"), p);
        }
    }

    fn word_part(&mut self, label: &str, p: &WordPart) {
        let node = Node::from(p);
        match p {
            WordPart::Lit(l) => self.lit(label, l),
            WordPart::SglQuoted(s) => {
                let l = self
                    .line(label, "SglQuoted", Some(node))
                    .pos("Left", s.left)
                    .pos("Right", s.right)
                    .flag("Dollar", s.dollar)
                    .str("Value", &s.value);
                self.emit(l);
            }
            WordPart::DblQuoted(q) => {
                let l = self
                    .line(label, "DblQuoted", Some(node))
                    .pos("Left", q.left)
                    .pos("Right", q.right)
                    .flag("Dollar", q.dollar);
                self.emit(l);
                self.child(|d| d.parts(&q.parts));
            }
            WordPart::ParamExp(pe) => {
                let mut l = self
                    .line(label, "ParamExp", Some(node))
                    .pos("Dollar", pe.dollar)
                    .pos("Rbrace", pe.rbrace)
                    .flag("Short", pe.short)
                    .flag("Excl", pe.excl)
                    .flag("Length", pe.length);
                if let Some(n) = pe.names {
                    l = l.op("Names", n);
                }
                self.emit(l);
                self.child(|d| {
                    if let Some(p) = &pe.param {
                        d.lit("Param", p);
                    }
                    if let Some(x) = &pe.index {
                        d.arithm("Index", x);
                    }
                    if let Some(s) = &pe.slice {
                        let l = d.line("Slice", "Slice", None);
                        d.emit(l);
                        d.child(|d| {
                            if let Some(x) = &s.offset {
                                d.arithm("Offset", x);
                            }
                            if let Some(x) = &s.length {
                                d.arithm("Length", x);
                            }
                        });
                    }
                    if let Some(r) = &pe.repl {
                        let l = d.line("Repl", "Replace", None).flag("All", r.all);
                        d.emit(l);
                        d.child(|d| {
                            if let Some(w) = &r.orig {
                                d.word("Orig", w);
                            }
                            if let Some(w) = &r.with {
                                d.word("With", w);
                            }
                        });
                    }
                    if let Some(e) = &pe.exp {
                        let l = d.line("Exp", "Expansion", None).op("Op", e.op);
                        d.emit(l);
                        d.child(|d| {
                            if let Some(w) = &e.word {
                                d.word("Word", w);
                            }
                        });
                    }
                });
            }
            WordPart::CmdSubst(c) => {
                let l = self
                    .line(label, "CmdSubst", Some(node))
                    .pos("Left", c.left)
                    .pos("Right", c.right)
                    .flag("Backquotes", c.backquotes)
                    .flag("TempFile", c.temp_file)
                    .flag("ReplyVar", c.reply_var);
                self.emit(l);
                self.child(|d| d.stmts("Stmts", &c.stmts));
            }
            WordPart::ArithmExp(a) => {
                let l = self
                    .line(label, "ArithmExp", Some(node))
                    .pos("Left", a.left)
                    .pos("Right", a.right)
                    .flag("Bracket", a.bracket);
                self.emit(l);
                self.child(|d| d.arithm("X", &a.x));
            }
            WordPart::ProcSubst(p) => {
                let l = self
                    .line(label, "ProcSubst", Some(node))
                    .pos("OpPos", p.op_pos)
                    .pos("Rparen", p.rparen)
                    .op("Op", p.op);
                self.emit(l);
                self.child(|d| d.stmts("Stmts", &p.stmts));
            }
            WordPart::ExtGlob(e) => {
                let l = self.line(label, "ExtGlob", Some(node)).pos("OpPos", e.op_pos).op("Op", e.op);
                self.emit(l);
                self.child(|d| d.lit("Pattern", &e.pattern));
            }
        }
    }

    fn arithm(&mut self, label: &str, x: &ArithmExpr) {
        let node = Node::from(x);
        match x {
            ArithmExpr::BinaryArithm(b) => {
                let l = self.line(label, "BinaryArithm", Some(node)).pos("OpPos", b.op_pos).op("Op", b.op);
                self.emit(l);
                self.child(|d| {
                    d.arithm("X", &b.x);
                    d.arithm("Y", &b.y);
                });
            }
            ArithmExpr::UnaryArithm(u) => {
                let l = self
                    .line(label, "UnaryArithm", Some(node))
                    .pos("OpPos", u.op_pos)
                    .op("Op", u.op)
                    .flag("Post", u.post);
                self.emit(l);
                self.child(|d| d.arithm("X", &u.x));
            }
            ArithmExpr::ParenArithm(p) => {
                let l = self.line(label, "ParenArithm", Some(node)).pos("Lparen", p.lparen).pos("Rparen", p.rparen);
                self.emit(l);
                self.child(|d| d.arithm("X", &p.x));
            }
            ArithmExpr::Word(w) => self.word(label, w),
        }
    }

    fn test(&mut self, label: &str, x: &TestExpr) {
        let node = Node::from(x);
        match x {
            TestExpr::BinaryTest(b) => {
                let l = self.line(label, "BinaryTest", Some(node)).pos("OpPos", b.op_pos).op("Op", b.op);
                self.emit(l);
                self.child(|d| {
                    d.test("X", &b.x);
                    d.test("Y", &b.y);
                });
            }
            TestExpr::UnaryTest(u) => {
                let l = self.line(label, "UnaryTest", Some(node)).pos("OpPos", u.op_pos).op("Op", u.op);
                self.emit(l);
                self.child(|d| d.test("X", &u.x));
            }
            TestExpr::ParenTest(p) => {
                let l = self.line(label, "ParenTest", Some(node)).pos("Lparen", p.lparen).pos("Rparen", p.rparen);
                self.emit(l);
                self.child(|d| d.test("X", &p.x));
            }
            TestExpr::Word(w) => self.word(label, w),
        }
    }
}

/// Compares the dump of each case, and reports the first few differences with the line where they start.
fn check(cases: &[Case]) -> (usize, Vec<String>) {
    let mut failures = Vec::new();
    for c in cases {
        let have = dump(&c.script);
        if have != c.want {
            let line = have.lines().zip(c.want.lines()).position(|(a, b)| a != b).unwrap_or(0);
            failures.push(format!(
                "{}: {:?}\n  want: {:?}\n  have: {:?}",
                c.name,
                c.script.chars().take(120).collect::<String>(),
                c.want.lines().nth(line).unwrap_or(""),
                have.lines().nth(line).unwrap_or(""),
            ));
        }
    }
    (cases.len(), failures)
}

fn check_file(path: &Path) {
    let text = std::fs::read_to_string(path).unwrap_or_else(|e| panic!("{}: {e}", path.display()));
    let cases = read_cases(&text);
    assert!(!cases.is_empty(), "{} has no case", path.display());
    let (n, failures) = check(&cases);
    assert!(
        failures.is_empty(),
        "{} of {n} scripts of {} differ from mvdan.cc/sh:\n{}",
        failures.len(),
        path.display(),
        failures.iter().take(20).cloned().collect::<Vec<_>>().join("\n")
    );
}

fn data(name: &str) -> std::path::PathBuf {
    Path::new(env!("CARGO_MANIFEST_DIR")).join("tests").join("data").join(name)
}

#[test]
fn edge_cases() {
    check_file(&data("edge_cases.txt"));
}

#[test]
fn corpus_sample() {
    check_file(&data("corpus.txt"));
}

/// The whole corpus, written by `JACTIONLINT_RUST_SHELL_FULL=<file> go test -run TestRustShellAST`.
#[test]
fn full_corpus() {
    if let Ok(path) = std::env::var("JACTIONLINT_RUST_SHELL_FULL") {
        check_file(Path::new(&path));
    }
}

/// The lexer reads a line of comments after another in a loop: mvdan.cc/sh calls itself for each, which overflowed
/// the stack of a Rust thread (2 MiB by default) with many lines. The tree is that of the script without them.
#[test]
fn many_comment_lines() {
    std::thread::Builder::new()
        .spawn(|| {
            let comments = "# a comment\n  #\t\n".repeat(100_000);
            for (src, want) in [
                (format!("{comments}a\n{comments}b {comments}"), "a\nb\n"),
                (format!("a\n{comments}"), "a\n"),
                (format!("a $(\n{comments}b\n)\n"), "a $(\nb\n)\n"),
            ] {
                // the positions differ
                let shape = |s: &str| dump(s).replace(|c: char| c.is_ascii_digit(), "");
                assert!(!shape(want).starts_with("error"));
                assert_eq!(shape(&src), shape(want));
            }
        })
        .unwrap()
        .join()
        .unwrap();
}
