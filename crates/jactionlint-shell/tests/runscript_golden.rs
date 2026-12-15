//! TestGolden of internal/runscript of v2: every script of tests/data/scripts is analyzed and compared with the
//! .golden file next to it, which v2 wrote; `JACTIONLINT_UPDATE_GOLDEN=1` writes them again. scripts/real-* are `run:`
//! scripts of real workflows, adv-* are hand written adversarial ones.

use std::fmt::Write as _;
use std::path::Path;

use jactionlint_core::gofmt::go_quote;
use jactionlint_shell::runscript::{AnalyzeError, Script, Word, analyze, go_quotes};

/// dump of dump_test.go: everything the analyzer found in a stable text form.
fn dump(s: &Script) -> String {
    let mut b = String::new();
    macro_rules! pf {
        ($($arg:tt)*) => {{
            writeln!(b, $($arg)*).unwrap();
        }};
    }
    let word = |w: Option<&Word>| -> String {
        let Some(w) = w else {
            return "<nil>".to_string();
        };
        let mut fl = Vec::new();
        if !w.exprs.is_empty() {
            fl.push("expr".to_string());
        }
        if !w.vars.is_empty() {
            fl.push(format!("var:{}", w.vars.join(",")));
        }
        if w.subst {
            fl.push("subst".to_string());
        }
        if w.glob {
            fl.push("glob".to_string());
        }
        if w.quoted {
            fl.push("quoted".to_string());
        }
        if w.is_expr() {
            fl.push("whole-expr".to_string());
        }
        if fl.is_empty() { go_quote(&w.value) } else { format!("{}[{}]", go_quote(&w.value), fl.join(" ")) }
    };
    for e in &s.exprs {
        pf!("expr {}:{} {}", e.loc.line, e.loc.col, go_quote(&e.text));
    }
    for c in &s.commands {
        let mut line = format!("cmd {}:{} name={}", c.loc.line, c.loc.col, go_quote(&c.name));
        if !c.tool.is_empty() {
            line += &format!(" tool={}", c.tool);
        }
        if !c.wrappers.is_empty() {
            line += &format!(" wrappers={}", c.wrappers.join(","));
        }
        if let Some(p) = c.pipeline {
            line += &format!(" pipe={}/{}", c.stage + 1, s.pipelines[p].stages.len());
        }
        pf!("{line}");
        for &a in &c.assigns {
            let a = &s.assignments[a];
            pf!("  assign {}={}", a.name, word(a.value.as_ref()));
        }
        if !c.flags.is_empty() {
            let fs: Vec<String> = c
                .flags
                .iter()
                .map(|f| match &f.value {
                    Some(v) => format!("{}={}", f.name, word(Some(v))),
                    None => f.name.clone(),
                })
                .collect();
            pf!("  flags {}", fs.join(" "));
        }
        if !c.positional.is_empty() {
            let ws: Vec<String> = c.positional.iter().map(|w| word(Some(w))).collect();
            pf!("  pos {}", ws.join(" "));
        }
        if let Some(inst) = c.installs() {
            pf!(
                "  install tool={} eco={} verb={} run={} global={} locked={} manifest={} reqs={}",
                inst.tool,
                inst.ecosystem,
                inst.verb,
                inst.run,
                inst.global,
                inst.locked,
                inst.from_manifest,
                inst.requirements.len()
            );
            for p in &inst.packages {
                pf!(
                    "    pkg {} name={} ver={} kind={} pinned={} dyn={} local={}",
                    go_quote(&p.spec),
                    go_quote(&p.name),
                    go_quote(&p.version),
                    p.kind,
                    p.pinned,
                    p.dynamic,
                    p.local
                );
            }
        }
        if let Some(p) = c.publishes() {
            pf!(
                "  publish tool={} verb={} kind={} dry={} registry={}",
                p.tool,
                go_quote(&p.verb),
                p.kind,
                p.dry_run,
                word(p.registry.as_deref())
            );
        }
    }
    for p in &s.pipelines {
        pf!("pipeline {}:{} stages={} negated={}", p.loc.line, p.loc.col, p.stages.len(), p.negated);
    }
    for r in &s.redirects {
        let mut line = format!(
            "redirect {}:{} op={} fd={} target={} append={} write={}",
            r.loc.line,
            r.loc.col,
            go_quote(&r.op),
            go_quote(&r.fd),
            word(r.target.as_deref()),
            r.append,
            r.write
        );
        if r.group {
            line += &format!(" group inner={}", r.inner.len());
        }
        if r.tee {
            line += " tee";
        }
        if let Some(h) = &r.heredoc {
            line += &format!(
                " heredoc(delim={} quoted={} tabs={} exprs={} lines={})",
                go_quote(&h.delim),
                h.quoted,
                h.tabs,
                h.exprs.len(),
                h.body.matches('\n').count()
            );
        }
        pf!("{line}");
    }
    for a in &s.assignments {
        pf!(
            "assignment {}:{} {} value={} append={} array={}",
            a.loc.line,
            a.loc.col,
            a.name,
            word(a.value.as_ref()),
            a.append,
            a.array
        );
    }
    for name in ["GITHUB_ENV", "GITHUB_PATH", "GITHUB_OUTPUT", "GITHUB_STATE"] {
        for w in s.writes_to(&[name]) {
            pf!(
                "writes {name} at {}:{} append={} producers={} exprs={}",
                w.redirect.loc.line,
                w.redirect.loc.col,
                w.append,
                w.producers.len(),
                go_quotes(&w.exprs)
            );
        }
    }
    for sp in s.shell_pipes() {
        pf!(
            "shellpipe form={} downloader={} shell={} url={}",
            sp.form,
            go_quote(&s.commands[sp.downloader].name),
            go_quote(&s.commands[sp.shell].name),
            word(sp.url.as_deref())
        );
    }
    b
}

#[test]
fn golden() {
    let dir = Path::new(env!("CARGO_MANIFEST_DIR")).join("tests/data/scripts");
    let mut files: Vec<_> = std::fs::read_dir(&dir)
        .unwrap_or_else(|e| panic!("{}: {e}", dir.display()))
        .map(|e| e.unwrap().path())
        .filter(|p| p.extension().is_some_and(|e| e == "sh"))
        .collect();
    files.sort();
    assert!(files.len() >= 80, "scripts not found ({})", files.len());
    let mut failures = Vec::new();
    for f in &files {
        let src = std::fs::read_to_string(f).unwrap();
        let got = match analyze(&src, "") {
            Ok(s) => dump(&s),
            Err(e @ AnalyzeError::UnsupportedShell) => panic!("{}: {e}", f.display()),
            Err(_) => "parse error\n".to_string(),
        };
        if std::env::var_os("JACTIONLINT_UPDATE_GOLDEN").is_some() {
            std::fs::write(f.with_extension("golden"), &got).unwrap();
            continue;
        }
        let want = std::fs::read_to_string(f.with_extension("golden")).unwrap();
        if got != want {
            failures.push(format!("{} differs from the golden file:\n{got}\n--- want\n{want}", f.display()));
        }
    }
    assert!(failures.is_empty(), "{} of {} scripts differ:\n{}", failures.len(), files.len(), failures.join("\n"));
}
