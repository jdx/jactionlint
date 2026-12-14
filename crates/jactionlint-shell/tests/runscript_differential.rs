//! Differential test of the runscript module against internal/runscript of v2, whose output is in
//! tests/data/runscript.txt: TestRustRunscript in rust_runscript_test.go analyzes each script of the corpus of the
//! shell parser and writes the script and a dump of everything runscript finds in it. This test analyzes the same
//! scripts and makes the same dump, which must be identical.
//!
//! Regenerate the fixture with `JACTIONLINT_UPDATE_RUST_SHELL=1 go test -run TestRustRunscript` at the root of the
//! repository. To compare every script of the corpus instead of the committed sample:
//!
//! ```text
//! JACTIONLINT_RUST_RUNSCRIPT_FULL=/tmp/runscript-full.txt go test -run TestRustRunscript
//! JACTIONLINT_RUST_RUNSCRIPT_FULL=/tmp/runscript-full.txt cargo test -p jactionlint-shell --test runscript_differential
//! ```

use std::collections::HashMap;
use std::fmt::Write as _;
use std::path::Path;
use std::sync::Arc;

use jactionlint_core::gofmt::go_quote;
use jactionlint_shell::runscript::{
    AnalyzeError, Loc, Origin, Script, Word, analyze, check_invariants, go_quotes, syntax_error,
};

/// A script of the fixture and the dump of v2.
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

fn loc(l: &Loc) -> String {
    format!("{}-{}@{}:{}", l.offset, l.end, l.line, l.col)
}

fn list(ids: &[usize]) -> String {
    let v: Vec<String> = ids.iter().map(|i| i.to_string()).collect();
    format!("[{}]", v.join(" "))
}

fn idx(i: Option<usize>) -> String {
    i.map_or("-".to_string(), |i| i.to_string())
}

fn word(s: &Script, w: Option<&Word>) -> String {
    let Some(w) = w else {
        return "nil".to_string();
    };
    let flags: Vec<&str> = [
        (w.quoted, "quoted"),
        (w.glob, "glob"),
        (w.subst, "subst"),
        (w.proc_subst, "procsubst"),
        (w.is_expr(), "whole"),
        (w.has_expr(), "hasexpr"),
        (w.literal(), "literal"),
        (w.dynamic(), "dynamic"),
    ]
    .into_iter()
    .filter_map(|(on, name)| on.then_some(name))
    .collect();
    let vn = s.var_name(Some(w));
    format!(
        "{{{} raw={} value={} exprs={} vars={} [{}] var={} varname={},{} subs={}}}",
        loc(&w.loc),
        go_quote(&w.raw),
        go_quote(&w.value),
        go_quotes(&w.exprs),
        go_quotes(&w.vars),
        flags.join(" "),
        go_quote(w.var().unwrap_or("")),
        go_quote(vn.as_deref().unwrap_or("")),
        vn.is_some(),
        list(&w.subs)
    )
}

fn aword(s: &Script, w: Option<&Arc<Word>>) -> String {
    word(s, w.map(|w| &**w))
}

/// The dump of rustRunscriptDump in rust_runscript_test.go.
fn dump(script: &str) -> String {
    let mut b = String::new();
    macro_rules! pf {
        ($($arg:tt)*) => {{
            writeln!(b, $($arg)*).unwrap();
        }};
    }
    if let Some(p) = syntax_error(script) {
        pf!("syntax-error {} {}", p.offset, go_quote(&p.text));
    }
    let s = match analyze(script, "bash") {
        Ok(s) => s,
        Err(e @ AnalyzeError::UnsupportedShell) => {
            pf!("error {}", go_quote(&e.to_string()));
            return b;
        }
        Err(e) => {
            pf!("parse-error {}", go_quote(&e.to_string()));
            return b;
        }
    };
    if let Err(e) = check_invariants(&s) {
        pf!("invariants {}", go_quote(&e));
    }
    for e in &s.exprs {
        pf!("expr {} text={} raw={}", loc(&e.loc), go_quote(&e.text), go_quote(&e.raw));
    }
    for (i, c) in s.commands.iter().enumerate() {
        assert_eq!(c.index, i);
        let pipe = match c.pipeline {
            Some(p) => format!("{p}/{}", c.stage),
            None => "-".to_string(),
        };
        pf!(
            "cmd {i} {} name={} tool={} wrappers={} decl={} tested={} andonly={} loopcond={} loopbody={} infunc={} cond={} pipe={pipe} verb={} sub1={}",
            loc(&c.loc),
            go_quote(&c.name),
            go_quote(&c.tool),
            go_quotes(&c.wrappers),
            c.decl,
            c.tested,
            c.and_only,
            c.loop_cond,
            c.loop_body,
            c.in_func,
            c.cond,
            go_quote(c.verb()),
            go_quote(c.sub(1))
        );
        let mut name = "nil".to_string();
        for (j, w) in c.words.iter().enumerate() {
            pf!("  word {}", aword(&s, Some(w)));
            if c.is_name_word(w) && name == "nil" {
                name = j.to_string();
            }
        }
        if c.name_word.is_some() && name == "nil" {
            name = format!("other {}", aword(&s, c.name_word.as_ref()));
        }
        pf!("  nameword {name}");
        for w in &c.args {
            pf!("  arg {}", aword(&s, Some(w)));
        }
        for f in &c.flags {
            pf!("  flag {} word={} value={}", go_quote(&f.name), aword(&s, Some(&f.word)), aword(&s, f.value.as_ref()));
        }
        for w in &c.positional {
            pf!("  pos {}", aword(&s, Some(w)));
        }
        pf!(
            "  assigns=[{}] redirects=[{}]",
            list(&c.assigns).trim_matches(['[', ']']),
            list(&c.redirects).trim_matches(['[', ']'])
        );
        if let Some(inst) = c.installs() {
            pf!(
                "  install cmd={} tool={} eco={} verb={} run={} global={} locked={} noscripts={} manifest={}",
                inst.cmd,
                go_quote(&inst.tool),
                go_quote(inst.ecosystem),
                go_quote(&inst.verb),
                inst.run,
                inst.global,
                inst.locked,
                inst.no_scripts,
                inst.from_manifest
            );
            for p in &inst.packages {
                pf!(
                    "    pkg spec={} name={} ver={} kind={} pinned={} dyn={} local={} word={}",
                    go_quote(&p.spec),
                    go_quote(&p.name),
                    go_quote(&p.version),
                    p.kind,
                    p.pinned,
                    p.dynamic,
                    p.local,
                    aword(&s, Some(&p.word))
                );
            }
            for w in &inst.requirements {
                pf!("    req {}", aword(&s, Some(w)));
            }
        }
        if let Some(p) = c.publishes() {
            pf!(
                "  publish cmd={} tool={} verb={} kind={} dry={} registry={}",
                p.cmd,
                go_quote(&p.tool),
                go_quote(&p.verb),
                go_quote(p.kind),
                p.dry_run,
                aword(&s, p.registry.as_ref())
            );
        }
        if let Some((sh, str)) = c.shell_string() {
            pf!("  shellstring {} {}", go_quote(&sh), aword(&s, Some(&str)));
        }
        if let Some((interp, code)) = c.inline_code() {
            pf!("  inline {} {}", go_quote(interp), aword(&s, Some(&code)));
        }
        pf!("  replace={} stdin={} shell={}", go_quote(&c.replace_string()), c.reads_stdin(), c.is_shell());
    }
    for (i, p) in s.pipelines.iter().enumerate() {
        pf!("pipeline {i} {} negated={} tested={}", loc(&p.loc), p.negated, p.tested);
        for st in &p.stages {
            pf!("  stage {} cmds={}", loc(&st.loc), list(&st.commands));
        }
    }
    for (i, r) in s.redirects.iter().enumerate() {
        pf!(
            "redirect {i} {} op={} fd={} target={} append={} write={} cmd={} group={} inner={} tee={}",
            loc(&r.loc),
            go_quote(&r.op),
            go_quote(&r.fd),
            aword(&s, r.target.as_ref()),
            r.append,
            r.write,
            idx(r.cmd),
            r.group,
            list(&r.inner),
            r.tee
        );
        if let Some(h) = &r.heredoc {
            pf!(
                "  heredoc {} delim={} quoted={} tabs={} body={} exprs={}",
                loc(&h.loc),
                go_quote(&h.delim),
                h.quoted,
                h.tabs,
                go_quote(&h.body),
                go_quotes(&h.exprs)
            );
        }
    }
    for (i, a) in s.assignments.iter().enumerate() {
        pf!(
            "assignment {i} {} name={} value={} append={} array={} cond={} cmd={}",
            loc(&a.loc),
            go_quote(&a.name),
            word(&s, a.value.as_ref()),
            a.append,
            a.array,
            a.cond,
            idx(a.cmd)
        );
    }
    for g in &s.guards {
        pf!(
            "guard {} var={} regex={} literals={} bare={} scope={}",
            loc(&g.loc),
            go_quote(&g.var),
            go_quote(&g.regex),
            go_quotes(&g.literals),
            g.bare,
            g.scope_end
        );
    }
    for t in &s.totals {
        pf!("total {} name={}", loc(&t.loc), go_quote(&t.name));
    }
    for v in &s.for_vars {
        pf!("forvar {} name={}", loc(&v.loc), go_quote(&v.name));
        for w in &v.items {
            pf!("  item {}", word(&s, Some(w)));
        }
    }
    if !s.funcs.is_empty() {
        pf!("funcs {}", go_quotes(&s.funcs));
    }
    let redirect_index: HashMap<*const _, usize> =
        s.redirects.iter().enumerate().map(|(i, r)| (r as *const _, i)).collect();
    for w in s.writes_to(&["GITHUB_ENV", "GITHUB_PATH", "GITHUB_OUTPUT", "GITHUB_STATE"]) {
        let heredoc = w
            .heredoc
            .and_then(|h| s.redirects.iter().position(|r| r.heredoc.as_ref().is_some_and(|rh| std::ptr::eq(rh, h))));
        pf!(
            "write var={} redirect={} append={} producers={} heredoc={} exprs={}",
            go_quote(&w.var),
            redirect_index[&(w.redirect as *const _)],
            w.append,
            list(&w.producers),
            idx(heredoc),
            go_quotes(&w.exprs)
        );
    }
    for p in s.shell_pipes() {
        pf!(
            "shellpipe form={} downloader={} shell={} url={} pipeline={}",
            go_quote(p.form),
            p.downloader,
            p.shell,
            aword(&s, p.url.as_ref()),
            idx(p.pipeline)
        );
    }
    let n = s.source.len();
    let ranges = |is_in: &dyn Fn(usize) -> bool| {
        let mut out = Vec::new();
        let mut start = None;
        for off in 0..=n + 1 {
            let on = off <= n && is_in(off);
            match (on, start) {
                (true, None) => start = Some(off),
                (false, Some(st)) => {
                    out.push(format!("{st}-{off}"));
                    start = None;
                }
                _ => {}
            }
        }
        out.join(" ")
    };
    let r = ranges(&|o| s.in_split_list(o));
    if !r.is_empty() {
        pf!("split {r}");
    }
    let r = ranges(&|o| s.in_assign_value(o));
    if !r.is_empty() {
        pf!("assign-value {r}");
    }
    let origins = [
        Origin { line: 3, col: 7, literal: true, indent: 4, ..Default::default() },
        Origin { line: 3, col: 7, literal: true, ..Default::default() },
        Origin { line: 5, col: 12, ..Default::default() },
        Origin { line: 5, col: 12, quoted: true, ..Default::default() },
    ];
    let mut offsets = vec![0, n / 3, n / 2, n, n + 10];
    for c in &s.commands {
        offsets.push(c.loc.offset);
        offsets.push(c.loc.end);
    }
    let mut ps = Vec::new();
    for off in offsets {
        for o in &origins {
            let p = s.position(o, off);
            ps.push(format!("{}:{}:{}", p.line, p.col, p.exact));
        }
    }
    pf!("positions {}", ps.join(" "));
    b
}

fn check_file(path: &Path) {
    let text = std::fs::read_to_string(path).unwrap_or_else(|e| panic!("{}: {e}", path.display()));
    let cases = read_cases(&text);
    assert!(!cases.is_empty(), "{} has no case", path.display());
    let mut failures = Vec::new();
    for c in &cases {
        let have = dump(&c.script);
        if have != c.want {
            failures.push(format!("--- {}\n{}\n--- want\n{}--- have\n{}", c.name, c.script, c.want, have));
        }
    }
    eprintln!(
        "{}: {} of {} scripts match internal/runscript",
        path.display(),
        cases.len() - failures.len(),
        cases.len()
    );
    assert!(
        failures.is_empty(),
        "{} of {} scripts of {} differ from internal/runscript:\n{}",
        failures.len(),
        cases.len(),
        path.display(),
        failures.iter().take(5).cloned().collect::<Vec<_>>().join("\n")
    );
}

fn data(name: &str) -> std::path::PathBuf {
    Path::new(env!("CARGO_MANIFEST_DIR")).join("tests").join("data").join(name)
}

#[test]
fn corpus_sample() {
    check_file(&data("runscript.txt"));
}

/// The whole corpus, written by `JACTIONLINT_RUST_RUNSCRIPT_FULL=<file> go test -run TestRustRunscript`.
#[test]
fn full_corpus() {
    if let Ok(path) = std::env::var("JACTIONLINT_RUST_RUNSCRIPT_FULL") {
        check_file(Path::new(&path));
    }
}
