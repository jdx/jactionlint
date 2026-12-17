//! The tests of internal/runscript: analyze_test.go, exec_test.go, flow_test.go, syntax_error_test.go,
//! windows_spelling_test.go and the invariants of fuzz_test.go. TestGolden is tests/runscript_golden.rs.

use std::collections::{BTreeMap, BTreeSet};

use std::sync::Arc;

use super::install::ref_pinned;
use super::*;
use crate::syntax;

fn must_analyze(src: &str) -> Script {
    analyze(src, "bash").unwrap_or_else(|e| panic!("analyze({src:?}): {e}"))
}

fn values(ws: &[Arc<Word>]) -> Vec<String> {
    ws.iter().map(|w| w.value.clone()).collect()
}

#[test]
fn supports_shells() {
    for (shell, want) in [
        ("", true),
        ("bash", true),
        ("sh", true),
        ("bash -e {0}", true),
        ("bash --noprofile --norc -eo pipefail {0}", true),
        ("/bin/bash", true),
        ("/usr/bin/env bash", false),
        ("sh -e {0}", true),
        ("bash.exe", true),
        ("pwsh", false),
        ("powershell", false),
        ("cmd", false),
        ("cmd /D /E:ON /V:OFF /S /C \"CALL \"{0}\"\"", false),
        ("python", false),
        ("python {0}", false),
        ("node", false),
        ("zsh", false),
        ("ruby {0}", false),
        ("bashism", false),
    ] {
        assert_eq!(supports_shell(shell), want, "supports_shell({shell:?})");
    }
}

#[test]
fn analyze_errors() {
    assert_eq!(analyze("echo hi", "pwsh").unwrap_err(), AnalyzeError::UnsupportedShell);
    for src in ["if true; then", "echo \"x", "echo ${{ x", "fi", "((", "echo $(", "cat <<EOF\nx", "case x in"] {
        let err = analyze(src, "bash").unwrap_err();
        assert!(err.is_parse_error() && matches!(err, AnalyzeError::Parse(_)), "{src:?}: {err:?}");
        assert!(err.to_string().contains("runscript"), "{src:?}: bad error {err}");
    }
    for src in ["", "\n", "# only a comment", "   ", "echo"] {
        assert!(analyze(src, "").is_ok(), "{src:?}");
    }
}

#[test]
fn expressions() {
    let s = must_analyze("echo ${{ a }}${{b}} \"x${{ format('}}', c) }}\"\nfoo ${{\n d\n}}");
    let got: Vec<&str> = s.exprs.iter().map(|e| e.text.as_str()).collect();
    assert_eq!(got, ["a", "b", "format('}}', c)", "d"]);
    let w = &s.commands[0].args[0];
    assert!(
        w.value == "${{ a }}${{b}}" && w.exprs == ["a", "b"] && !w.is_expr() && !w.literal() && w.dynamic(),
        "word {w:?}"
    );
    let w = &s.commands[0].args[1];
    assert!(w.value == "x${{ format('}}', c) }}" && w.quoted, "quoted word {w:?}");
    let w = &s.commands[1].args[0];
    assert!(w.is_expr() && w.loc.line == 2 && w.loc.col == 5, "multi-line word {w:?}");
    // an expression is not confused with real text that looks like its placeholder
    let s = must_analyze("echo X0___ ${{ a }} X0_____");
    assert_eq!(values(&s.commands[0].args), ["X0___", "${{ a }}", "X0_____"]);
}

#[test]
fn many_expressions() {
    // more expressions than the placeholder of the shortest ones can number
    let src = "echo ${{}} ${{ x }}\n".repeat(1500);
    let s = must_analyze(&src);
    assert_eq!((s.exprs.len(), s.commands.len()), (3000, 1500));
    for c in &s.commands[..3] {
        assert_eq!(c.args[1].value, "${{ x }}");
    }
}

#[test]
fn words() {
    #[allow(clippy::type_complexity)]
    let tests: &[(&str, &str, bool, bool, bool, &str, &[&str])] = &[
        ("echo plain", "plain", false, false, false, "", &[]),
        ("echo 'single $X'", "single $X", true, false, false, "", &[]),
        ("echo \"dq $X end\"", "dq $X end", true, false, false, "", &["X"]),
        ("echo \"$X\"", "$X", true, false, false, "X", &["X"]),
        ("echo \"${X}\"", "${X}", true, false, false, "X", &["X"]),
        ("echo ${X}", "${X}", false, false, false, "X", &["X"]),
        ("echo ${X:-d}", "${X:-d}", false, false, false, "", &["X"]),
        ("echo ${#X}", "${#X}", false, false, false, "", &["X"]),
        ("echo $X/y", "$X/y", false, false, false, "", &["X"]),
        ("echo $X_Y", "$X_Y", false, false, false, "X_Y", &["X_Y"]),
        ("echo a\\ b", "a b", false, false, false, "", &[]),
        (r#"echo "a\"b\$c\d""#, r#"a"b$c\d"#, true, false, false, "", &[]),
        ("echo *.go", "*.go", false, true, false, "", &[]),
        ("echo \"*.go\"", "*.go", true, false, false, "", &[]),
        ("echo ~/x", "~/x", false, true, false, "", &[]),
        ("echo $(date)", "$(date)", false, false, true, "", &[]),
        ("echo `date`", "`date`", false, false, true, "", &[]),
        ("echo $((1+2))", "$((1+2))", false, false, true, "", &[]),
        ("echo a\"b\"'c'", "abc", true, false, false, "", &[]),
    ];
    for &(src, value, quoted, glob, subs, var_name, vars) in tests {
        let s = must_analyze(src);
        let w = &s.commands[0].args[0];
        assert!(
            w.value == value
                && w.quoted == quoted
                && w.glob == glob
                && w.subst == subs
                && w.var().unwrap_or("") == var_name
                && w.vars == vars,
            "{src:?}: {w:?}"
        );
        if src == "echo plain" {
            assert!(w.literal() && !w.dynamic(), "plain must be literal");
        }
    }
}

#[test]
fn words_in_substitutions() {
    let s = must_analyze(r#"echo "$(curl -s https://x | head -1) $(date)" <(cat f)"#);
    assert_eq!(s.commands.len(), 5); // echo curl head date cat
    let echo = &s.commands[0];
    assert_eq!(echo.args[0].subs.len(), 3);
    let w = &echo.args[1];
    assert!(w.proc_subst && w.subs.len() == 1 && s.commands[w.subs[0]].name == "cat", "proc subst {w:?}");
    assert!(s.pipelines.len() == 1 && s.pipelines[0].stages.len() == 2);
}

#[test]
fn flags() {
    let s = must_analyze("pip install -yq --index-url=U --extra-index-url V -rreq.txt -c c.txt -- -weird pkg");
    let c = &s.commands[0];
    let got: Vec<String> =
        c.flags.iter().map(|f| format!("{}={}", f.name, f.value.as_ref().map_or("", |v| v.value.as_str()))).collect();
    assert_eq!(got, ["-yq=", "--index-url=U", "--extra-index-url=V", "-r=req.txt", "-c=c.txt"]);
    assert_eq!(values(&c.positional), ["install", "-weird", "pkg"]);
    for n in ["-y", "-q", "-yq", "--index-url", "-r", "-c"] {
        assert!(c.has_flag(&[n]), "has_flag({n:?})");
    }
    for n in ["-x", "--yes", "-i", "--index", "-u"] {
        assert!(!c.has_flag(&[n]), "has_flag({n:?})");
    }
    assert!(c.has_flag(&["--nope", "-q"]) && c.flag(&["-q"]).is_some());
    assert_eq!(c.flag_values(&["--index-url", "--extra-index-url"]).len(), 2);
    assert_eq!((c.verb(), c.sub(1), c.sub(9)), ("install", "-weird", ""));
    // a value flag at the end of a cluster takes the next word
    let s = must_analyze("pip install -qr requirements.txt pkg");
    let r = s.commands[0].flag(&["-qr"]).expect("-qr");
    assert_eq!(r.value.as_ref().unwrap().value, "requirements.txt");
    assert_eq!(s.commands[0].sub(1), "pkg");
    // --version of tools is a flag, not a package
    for src in ["pip --version", "npm --version", "cargo --version", "go --version", "node --version"] {
        let s = must_analyze(src);
        assert!(s.commands[0].installs().is_none() && s.commands[0].positional.is_empty(), "{src:?}");
    }
}

#[test]
fn wrappers_and_tools() {
    let tests: &[(&str, &str, &str, &[&str], &str)] = &[
        ("pip install x", "pip", "pip", &[], "install x"),
        ("pip3.11 install x", "pip3.11", "pip", &[], "install x"),
        ("/usr/local/bin/pip3 install x", "pip3", "pip", &[], "install x"),
        ("python -m pip install x", "python", "pip", &[], "install x"),
        ("python3.12 -u -m pip install x", "python3.12", "pip", &[], "install x"),
        ("py -m pip install x", "py", "pip", &[], "install x"),
        ("python -m twine upload d/*", "python", "twine", &[], "upload d/*"),
        ("python -m build", "python", "", &[], "-m build"),
        ("python script.py", "python", "", &[], "script.py"),
        ("python -W ignore -m pip install x", "python", "pip", &[], "install x"),
        ("python -Wignore -m pip install x", "python", "pip", &[], "install x"),
        ("python -X utf8 -m pip install x", "python", "pip", &[], "install x"),
        ("python -Xutf8 -m pip install x", "python", "pip", &[], "install x"),
        ("python -OO -m pip install x", "python", "pip", &[], "install x"),
        ("python -uBE -m pip install x", "python", "pip", &[], "install x"),
        ("python -B -E -m pip install x", "python", "pip", &[], "install x"),
        ("python -uWignore -m pip install x", "python", "pip", &[], "install x"),
        ("python -um pip install x", "python", "pip", &[], "install x"),
        ("python -mpip install x", "python", "pip", &[], "install x"),
        ("python --check-hash-based-pycs always -m pip install x", "python", "pip", &[], "install x"),
        ("python3.12 -W error -X dev -m pip install x", "python3.12", "pip", &[], "install x"),
        ("py -3 -m pip install x", "py", "pip", &[], "install x"),
        ("py -3.12 -m pip install x", "py", "pip", &[], "install x"),
        ("py -3.12-64 -u -m pip install x", "py", "pip", &[], "install x"),
        ("python -c 'import x' -m pip install y", "python", "", &[], "-c import x -m pip install y"),
        ("python -c 'import pip'", "python", "", &[], "-c import pip"),
        ("python script.py -m pip install x", "python", "", &[], "script.py -m pip install x"),
        ("python -m pip", "python", "pip", &[], ""),
        ("sudo -E -u root apt-get install x", "apt-get", "apt", &["sudo"], "install x"),
        ("sudo env A=1 B=2 npm i x", "npm", "npm", &["sudo", "env"], "i x"),
        ("env -u FOO -- npm i x", "npm", "npm", &["env"], "i x"),
        ("timeout 30 cargo install x", "cargo", "cargo", &["timeout"], "install x"),
        ("time -p go install x", "go", "go", &[], "install x"),
        ("nice -n 5 gem install x", "gem", "gem", &["nice"], "install x"),
        ("command pip install x", "pip", "pip", &["command"], "install x"),
        ("cargo-binstall x", "cargo-binstall", "cargo", &[], "binstall x"),
        ("unknown install x", "unknown", "", &[], "install x"),
        ("pip.exe install x", "pip.exe", "pip", &[], "install x"),
    ];
    for &(src, name, tool, wrappers, args) in tests {
        let s = must_analyze(src);
        let c = &s.commands[0];
        assert!(
            c.name == name && c.tool == tool && c.wrappers == wrappers && values(&c.args).join(" ") == args,
            "{src:?}: name={:?} tool={:?} wrappers={:?} args={:?}",
            c.name,
            c.tool,
            c.wrappers,
            values(&c.args)
        );
    }
    // a dynamic command name
    let s = must_analyze("${{ matrix.tool }} install x");
    let c = &s.commands[0];
    assert!(c.name.is_empty() && c.name_word.as_ref().is_some_and(|w| w.is_expr()) && c.tool.is_empty());
    assert!(c.installs().is_none());
    let s = must_analyze("command -v pip");
    assert_eq!(s.commands[0].tool, "");
}

#[test]
fn assignments() {
    let s = must_analyze("A=1\nB+=x C=$(date) cmd arg\nexport D=2 E\ndeclare -a F=(a b)\nreadonly G=3");
    let got: Vec<String> =
        s.assignments.iter().map(|a| format!("{}:{}:{}:{}", a.name, a.append, a.array, a.cmd.is_some())).collect();
    assert_eq!(
        got,
        [
            "A:false:false:false",
            "B:true:false:true",
            "C:false:false:true",
            "D:false:false:true",
            "E:false:false:true",
            "F:false:true:true",
            "G:false:false:true"
        ]
    );
    let decl: Vec<&str> = s.commands.iter().filter(|c| c.decl).map(|c| c.name.as_str()).collect();
    assert_eq!(decl, ["export", "declare", "readonly"]);
}

#[test]
fn pipelines() {
    let s = must_analyze("a | b |& c\n! d | e\nf && g | h\n{ i | j; } | k\nl");
    let shape: Vec<String> = s.pipelines.iter().map(|p| format!("{}{}", p.stages.len(), p.negated)).collect();
    assert_eq!(shape, ["3false", "2true", "2false", "2false", "2false"]);
    for c in &s.commands {
        if c.name == "l" {
            assert!(c.pipeline.is_none(), "l is not piped");
        }
        if c.name == "b" {
            assert!(c.stage == 1 && c.pipeline.is_some(), "b stage {}", c.stage);
        }
        // the nested pipeline wins for the commands in it
        if c.name == "i" {
            assert_eq!(s.pipelines[c.pipeline.unwrap()].stages.len(), 2);
        }
    }
    // commands in substitutions are not stages of the pipeline of the command holding them
    let s = must_analyze("echo $(a | b) | c");
    assert_eq!(s.pipelines.len(), 2);
    let outer = &s.pipelines[0];
    assert_eq!(outer.stages[0].commands.len(), 1);
    assert_eq!(s.commands[outer.stages[0].commands[0]].name, "echo");
}

#[test]
fn redirects() {
    type R = (&'static str, &'static str, &'static str, bool, bool, bool, bool, bool);
    type Owned = (String, String, String, bool, bool, bool, bool, bool);
    let tests: &[(&str, &[R])] = &[
        ("echo >> f", &[(">>", "", "f", true, true, false, false, false)]),
        ("echo > f", &[(">", "", "f", false, true, false, false, false)]),
        ("echo >| f", &[(">|", "", "f", false, true, false, false, false)]),
        ("echo &> f", &[("&>", "", "f", false, true, false, false, false)]),
        ("echo &>> f", &[("&>>", "", "f", true, true, false, false, false)]),
        ("echo 2>&1", &[(">&", "2", "1", false, false, false, false, false)]),
        ("echo >&2", &[(">&", "", "2", false, false, false, false, false)]),
        ("echo >&f", &[(">&", "", "f", false, true, false, false, false)]),
        ("echo 2> err", &[(">", "2", "err", false, true, false, false, false)]),
        ("cat < in", &[("<", "", "in", false, false, false, false, false)]),
        ("cat <<E\nx\nE", &[("<<", "", "E", false, false, false, false, true)]),
        ("cat <<-E\n\tx\n\tE", &[("<<-", "", "E", false, false, false, false, true)]),
        ("cat <<< \"x\"", &[("<<<", "", "x", false, false, false, false, false)]),
        ("{ a; } >> f", &[(">>", "", "f", true, true, true, false, false)]),
        ("( a ) > f", &[(">", "", "f", false, true, true, false, false)]),
        ("while a; do b; done > f", &[(">", "", "f", false, true, true, false, false)]),
        (">> f", &[(">>", "", "f", true, true, false, false, false)]),
        (
            "a | tee -a f g",
            &[("tee", "", "f", true, true, false, true, false), ("tee", "", "g", true, true, false, true, false)],
        ),
        ("a | tee f", &[("tee", "", "f", false, true, false, true, false)]),
        ("a | tee", &[]),
        ("a | tee --append f", &[("tee", "", "f", true, true, false, true, false)]),
    ];
    for &(src, want) in tests {
        let s = must_analyze(src);
        let got: Vec<Owned> = s
            .redirects
            .iter()
            .map(|x| {
                (
                    x.op.clone(),
                    x.fd.clone(),
                    x.target.as_ref().map_or(String::new(), |t| t.value.clone()),
                    x.append,
                    x.write,
                    x.group,
                    x.tee,
                    x.heredoc.is_some(),
                )
            })
            .collect();
        let want: Vec<Owned> = want
            .iter()
            .map(|&(a, b, c, d, e, f, g, h)| (a.to_string(), b.to_string(), c.to_string(), d, e, f, g, h))
            .collect();
        assert_eq!(got, want, "{src:?}");
    }
    let s = must_analyze("cat <<-'EOF' > f\n\t${{ a }} $B\n\tEOF\n");
    let h = s.redirects.iter().find_map(|x| x.heredoc.as_ref()).expect("heredoc");
    assert!(h.delim == "EOF" && h.quoted && h.tabs && h.body == "\t${{ a }} $B\n" && h.exprs == ["a"], "{h:?}");
}

#[test]
fn writes_to() {
    let tests: &[(&str, &str, &[&str], usize)] = &[
        ("plain", "echo a >> $GITHUB_ENV", &["GITHUB_ENV"], 1),
        ("quoted", "echo a >> \"$GITHUB_ENV\"", &["GITHUB_ENV"], 1),
        ("braced", "echo a >> ${GITHUB_ENV}", &["GITHUB_ENV"], 1),
        ("quoted braced", "echo a >> \"${GITHUB_ENV}\"", &["GITHUB_ENV"], 1),
        ("truncate", "echo a > $GITHUB_ENV", &["GITHUB_ENV"], 1),
        ("no space", "echo a >>$GITHUB_ENV", &["GITHUB_ENV"], 1),
        ("prefix var", "echo a >> $GITHUB_ENV_x", &["GITHUB_ENV"], 0),
        ("longer var", "echo a >> $GITHUB_ENVIRONMENT", &["GITHUB_ENV"], 0),
        ("suffix var", "echo a >> $MY_GITHUB_ENV", &["GITHUB_ENV"], 0),
        ("dir join", "echo a >> $RUNNER_TEMP/$GITHUB_ENV", &["GITHUB_ENV"], 0),
        ("path suffix", "echo a >> \"$GITHUB_ENV/x\"", &["GITHUB_ENV"], 0),
        ("single quotes", "echo a >> '$GITHUB_ENV'", &["GITHUB_ENV"], 0),
        ("escaped", "echo a >> \\$GITHUB_ENV", &["GITHUB_ENV"], 0),
        ("default value", "echo a >> ${GITHUB_ENV:-/dev/null}", &["GITHUB_ENV"], 0),
        ("stdin redirect", "cat < $GITHUB_ENV", &["GITHUB_ENV"], 0),
        ("dup or file", "echo a >&$GITHUB_ENV", &["GITHUB_ENV"], 1),
        ("other file", "echo a >> $GITHUB_PATH", &["GITHUB_ENV"], 0),
        (
            "several names",
            "echo a >> $GITHUB_PATH\necho a >> $GITHUB_OUTPUT\necho a >> $GITHUB_ENV",
            &["GITHUB_PATH", "GITHUB_OUTPUT", "GITHUB_STATE"],
            2,
        ),
        ("tee -a", "echo a | tee -a $GITHUB_ENV", &["GITHUB_ENV"], 1),
        ("sudo tee", "echo a | sudo tee -a \"$GITHUB_ENV\" >/dev/null", &["GITHUB_ENV"], 1),
        ("tee other", "echo a | tee -a out.txt", &["GITHUB_ENV"], 0),
        ("group", "{ echo a; echo b; } >> $GITHUB_ENV", &["GITHUB_ENV"], 1),
        ("subshell", "( echo a ) >> $GITHUB_ENV", &["GITHUB_ENV"], 1),
        ("loop", "for i in 1 2; do echo $i; done >> $GITHUB_ENV", &["GITHUB_ENV"], 1),
        ("heredoc", "cat <<EOF >> $GITHUB_ENV\nA=1\nEOF", &["GITHUB_ENV"], 1),
        ("heredoc first", "cat >> $GITHUB_ENV <<EOF\nA=1\nEOF", &["GITHUB_ENV"], 1),
        ("alias", "F=$GITHUB_ENV\necho a >> \"$F\"", &["GITHUB_ENV"], 1),
        ("alias chain", "F=$GITHUB_ENV\nG=\"$F\"\necho a >> $G", &["GITHUB_ENV"], 1),
        ("export alias", "export F=$GITHUB_ENV; echo a >> $F", &["GITHUB_ENV"], 1),
        ("not an alias", "F=$GITHUB_ENV/x\necho a >> $F", &["GITHUB_ENV"], 0),
        ("in if", "if x; then echo a >> $GITHUB_ENV; fi", &["GITHUB_ENV"], 1),
        ("in function", "f() { echo a >> $GITHUB_ENV; }; f", &["GITHUB_ENV"], 1),
        ("in subst", "x=$(echo a >> $GITHUB_ENV)", &["GITHUB_ENV"], 1),
        ("no names", "echo a >> $GITHUB_ENV", &[], 0),
    ];
    for &(name, src, vars, want) in tests {
        let s = must_analyze(src);
        let ws = s.writes_to(vars);
        assert_eq!(ws.len(), want, "{name}: {src:?}");
        for w in &ws {
            assert!(!w.var.is_empty(), "{name}: incomplete write {w:?}");
        }
    }
}

#[test]
fn writes_to_details() {
    let s = must_analyze(concat!(
        "echo \"A=${{ github.event.title }}\" | tee -a $GITHUB_ENV\n",
        "{ echo a; echo \"B=${{ inputs.b }}\"; } >> \"$GITHUB_OUTPUT\"\n",
        "cat <<EOF >> $GITHUB_PATH\n${{ matrix.p }}\nEOF\n",
        "tee -a $GITHUB_ENV <<< \"C=${{ env.c }}\"\n",
        "echo a > $GITHUB_STATE"
    ));
    let got: Vec<String> = s
        .writes_to(&["GITHUB_ENV", "GITHUB_OUTPUT", "GITHUB_PATH", "GITHUB_STATE"])
        .iter()
        .map(|w| {
            format!(
                "{} append={} producers={} exprs={} heredoc={} tee={}",
                w.var,
                w.append,
                w.producers.len(),
                go_quotes(&w.exprs),
                w.heredoc.is_some(),
                w.redirect.tee
            )
        })
        .collect();
    assert_eq!(
        got,
        [
            r#"GITHUB_ENV append=true producers=2 exprs=["github.event.title"] heredoc=false tee=true"#,
            r#"GITHUB_OUTPUT append=true producers=2 exprs=["inputs.b"] heredoc=false tee=false"#,
            r#"GITHUB_PATH append=true producers=1 exprs=["matrix.p"] heredoc=true tee=false"#,
            r#"GITHUB_ENV append=true producers=1 exprs=["env.c"] heredoc=false tee=true"#,
            r#"GITHUB_STATE append=false producers=1 exprs=[] heredoc=false tee=false"#,
        ]
    );
}

type Pkg = (&'static str, &'static str, &'static str, &'static str, bool);

fn p(spec: &'static str, name: &'static str, ver: &'static str, kind: &'static str, pinned: bool) -> Pkg {
    (spec, name, ver, kind, pinned)
}

/// One case of TestInstalls: the script, tool, verb, run, global, locked, manifest, number of requirements and the
/// packages.
struct InstallCase {
    src: &'static str,
    tool: &'static str,
    verb: &'static str,
    flags: [bool; 4],
    reqs: usize,
    pkgs: Vec<Pkg>,
}

fn ic(
    src: &'static str,
    tool: &'static str,
    verb: &'static str,
    flags: [bool; 4],
    reqs: usize,
    pkgs: Vec<Pkg>,
) -> InstallCase {
    InstallCase { src, tool, verb, flags, reqs, pkgs }
}

const F: bool = false;
const T: bool = true;

#[test]
fn installs() {
    let (reg, path, git, url, dynk, module) = (KIND_REGISTRY, KIND_PATH, KIND_GIT, KIND_URL, KIND_DYNAMIC, KIND_MODULE);
    let tests = vec![
        // pip
        ic("pip install requests", "pip", "install", [F, F, F, F], 0, vec![p("requests", "requests", "", reg, F)]),
        ic(
            "pip install requests==2.0 'a>=1' 'b~=1.0' c==1.*",
            "pip",
            "install",
            [F, F, F, F],
            0,
            vec![
                p("requests==2.0", "requests", "==2.0", reg, T),
                p("a>=1", "a", ">=1", reg, F),
                p("b~=1.0", "b", "~=1.0", reg, F),
                p("c==1.*", "c", "==1.*", reg, F),
            ],
        ),
        ic(
            "pip install 'x[extra]==1.0; python_version<\"3.9\"'",
            "pip",
            "install",
            [F, F, F, F],
            0,
            vec![p("x[extra]==1.0; python_version<\"3.9\"", "x", "==1.0", reg, T)],
        ),
        ic("pip install -r r.txt --require-hashes", "pip", "install", [F, F, T, F], 1, vec![]),
        ic("pip install --upgrade pip", "pip", "install", [F, F, F, F], 0, vec![p("pip", "pip", "", reg, F)]),
        ic(
            "pip install -e . ./x.whl ../y.tgz /z.zip dist/*.whl",
            "pip",
            "install",
            [F, F, F, F],
            0,
            vec![
                p("./x.whl", "./x.whl", "", path, F),
                p("../y.tgz", "../y.tgz", "", path, F),
                p("/z.zip", "/z.zip", "", path, F),
                p("dist/*.whl", "dist/*.whl", "", path, F),
                p(".", ".", "", path, F),
            ],
        ),
        ic(
            "pip install git+https://github.com/o/r.git@v1.0 git+https://github.com/o/r@main git+https://github.com/o/r@0123abc git+ssh://git@github.com/o/r.git",
            "pip",
            "install",
            [F, F, F, F],
            0,
            vec![
                p("git+https://github.com/o/r.git@v1.0", "", "git+https://github.com/o/r.git@v1.0", git, T),
                p("git+https://github.com/o/r@main", "", "git+https://github.com/o/r@main", git, F),
                p("git+https://github.com/o/r@0123abc", "", "git+https://github.com/o/r@0123abc", git, T),
                p("git+ssh://git@github.com/o/r.git", "", "git+ssh://git@github.com/o/r.git", git, F),
            ],
        ),
        ic(
            "pip install https://x/y.whl#sha256=ab https://x/z.whl",
            "pip",
            "install",
            [F, F, F, F],
            0,
            vec![
                p("https://x/y.whl#sha256=ab", "", "https://x/y.whl#sha256=ab", url, T),
                p("https://x/z.whl", "", "https://x/z.whl", url, F),
            ],
        ),
        ic(
            "pip install 'p==$V' $OTHER ${{ inputs.p }} 'q==${{ inputs.v }}'",
            "pip",
            "install",
            [F, F, F, F],
            0,
            vec![
                p("p==$V", "p", "==$V", reg, T),
                p("$OTHER", "", "", dynk, F),
                p("${{ inputs.p }}", "", "", dynk, F),
                p("q==${{ inputs.v }}", "q", "==${{ inputs.v }}", reg, T),
            ],
        ),
        ic(
            "pip install --index-url https://i/simple --extra-index-url https://j pkg",
            "pip",
            "install",
            [F, F, F, F],
            0,
            vec![p("pkg", "pkg", "", reg, F)],
        ),
        ic(
            "python3 -m pip install -U pip==24.0",
            "pip",
            "install",
            [F, F, F, F],
            0,
            vec![p("pip==24.0", "pip", "==24.0", reg, T)],
        ),
        ic("sudo pip3 install x", "pip", "install", [F, F, F, F], 0, vec![p("x", "x", "", reg, F)]),
        // uv, pipx
        ic(
            "uv pip install --system a==1 b",
            "uv",
            "install",
            [F, F, F, F],
            0,
            vec![p("a==1", "a", "==1", reg, T), p("b", "b", "", reg, F)],
        ),
        ic("uv pip sync r.txt dev.txt", "uv", "sync", [F, F, T, F], 2, vec![]),
        ic("uv pip sync", "uv", "sync", [F, F, T, T], 0, vec![]),
        ic("uv tool install ruff", "uv", "install", [F, F, F, F], 0, vec![p("ruff", "ruff", "", reg, F)]),
        ic(
            "uv tool install --from 'ruff==0.4' ruff",
            "uv",
            "install",
            [F, F, F, F],
            0,
            vec![p("ruff==0.4", "ruff", "==0.4", reg, T)],
        ),
        ic(
            "uv tool run --from ruff==1 ruff check",
            "uv",
            "run",
            [T, F, F, F],
            0,
            vec![p("ruff==1", "ruff", "==1", reg, T)],
        ),
        ic("uvx ruff check .", "uvx", "run", [T, F, F, F], 0, vec![p("ruff", "ruff", "", reg, F)]),
        ic("uv add pytest", "uv", "add", [F, F, F, F], 0, vec![p("pytest", "pytest", "", reg, F)]),
        ic("uv sync --locked", "uv", "sync", [F, F, T, T], 0, vec![]),
        ic("uv run pytest", "", "", [F, F, F, F], 0, vec![]),
        ic("pipx install black", "pipx", "install", [F, F, F, F], 0, vec![p("black", "black", "", reg, F)]),
        ic(
            "pipx install --python python3.12 black==24",
            "pipx",
            "install",
            [F, F, F, F],
            0,
            vec![p("black==24", "black", "==24", reg, T)],
        ),
        ic("pipx run --spec ruff==1 ruff", "pipx", "run", [T, F, F, F], 0, vec![p("ruff==1", "ruff", "==1", reg, T)]),
        ic("pipx run ruff", "pipx", "run", [T, F, F, F], 0, vec![p("ruff", "ruff", "", reg, F)]),
        // node
        ic("npm install", "npm", "install", [F, F, F, T], 0, vec![]),
        ic("npm ci", "npm", "ci", [F, F, T, T], 0, vec![]),
        ic(
            "npm i -g typescript@5.4.2 eslint@^8 prettier@latest jest@29 @s/p@1.0.0 @s/q",
            "npm",
            "i",
            [F, T, F, F],
            0,
            vec![
                p("typescript@5.4.2", "typescript", "5.4.2", reg, T),
                p("eslint@^8", "eslint", "^8", reg, F),
                p("prettier@latest", "prettier", "latest", reg, F),
                p("jest@29", "jest", "29", reg, F),
                p("@s/p@1.0.0", "@s/p", "1.0.0", reg, T),
                p("@s/q", "@s/q", "", reg, F),
            ],
        ),
        ic(
            "npm install foo@1.2.3-beta.1 bar@v2.0.0 baz@${{ matrix.v }}",
            "npm",
            "install",
            [F, F, F, F],
            0,
            vec![
                p("foo@1.2.3-beta.1", "foo", "1.2.3-beta.1", reg, T),
                p("bar@v2.0.0", "bar", "v2.0.0", reg, T),
                p("baz@${{ matrix.v }}", "baz", "${{ matrix.v }}", reg, T),
            ],
        ),
        ic(
            "npm install ./a ../b.tgz file:../c d.tgz",
            "npm",
            "install",
            [F, F, F, F],
            0,
            vec![
                p("./a", "./a", "", path, F),
                p("../b.tgz", "../b.tgz", "", path, F),
                p("file:../c", "file:../c", "", path, F),
                p("d.tgz", "d.tgz", "", path, F),
            ],
        ),
        ic(
            "npm install o/r o/r#v1.0.0 github:o/r#0123abcd o/r#main git+https://h/r.git#semver:^1",
            "npm",
            "install",
            [F, F, F, F],
            0,
            vec![
                p("o/r", "o/r", "", git, F),
                p("o/r#v1.0.0", "o/r", "v1.0.0", git, T),
                p("github:o/r#0123abcd", "github:o/r", "0123abcd", git, T),
                p("o/r#main", "o/r", "main", git, F),
                p("git+https://h/r.git#semver:^1", "git+https://h/r.git", "semver:^1", git, F),
            ],
        ),
        ic(
            "npm install --prefix sub --registry https://r pkg",
            "npm",
            "install",
            [F, F, F, F],
            0,
            vec![p("pkg", "pkg", "", reg, F)],
        ),
        ic("npm run build", "", "", [F, F, F, F], 0, vec![]),
        ic("npm exec -- foo", "npm", "exec", [T, F, F, F], 0, vec![p("foo", "foo", "", reg, F)]),
        ic("npx --yes cra@5.0.1 app", "npx", "run", [T, F, F, F], 0, vec![p("cra@5.0.1", "cra", "5.0.1", reg, T)]),
        ic(
            "npx -p typescript@5 tsc",
            "npx",
            "run",
            [T, F, F, F],
            0,
            vec![p("typescript@5", "typescript", "5", reg, F)],
        ),
        ic("pnpm install --frozen-lockfile", "pnpm", "install", [F, F, T, T], 0, vec![]),
        ic(
            "pnpm add -D --filter w vitest@1.0.0",
            "pnpm",
            "add",
            [F, F, F, F],
            0,
            vec![p("vitest@1.0.0", "vitest", "1.0.0", reg, T)],
        ),
        ic("pnpm dlx cowsay@1.6.0", "pnpm", "dlx", [T, F, F, F], 0, vec![p("cowsay@1.6.0", "cowsay", "1.6.0", reg, T)]),
        ic("yarn", "yarn", "install", [F, F, F, T], 0, vec![]),
        ic("yarn install --immutable", "yarn", "install", [F, F, T, T], 0, vec![]),
        ic("yarn add x@1.0.0", "yarn", "add", [F, F, F, F], 0, vec![p("x@1.0.0", "x", "1.0.0", reg, T)]),
        ic("yarn global add serve", "yarn", "add", [F, T, F, F], 0, vec![p("serve", "serve", "", reg, F)]),
        ic("yarn build", "", "", [F, F, F, F], 0, vec![]),
        ic("bun add zod@3.22.4", "bun", "add", [F, F, F, F], 0, vec![p("zod@3.22.4", "zod", "3.22.4", reg, T)]),
        ic("bun install --frozen-lockfile", "bun", "install", [F, F, T, T], 0, vec![]),
        ic("bunx cowsay", "bunx", "run", [T, F, F, F], 0, vec![p("cowsay", "cowsay", "", reg, F)]),
        ic(
            "aube add lodash@4.17.21",
            "aube",
            "add",
            [F, F, F, F],
            0,
            vec![p("lodash@4.17.21", "lodash", "4.17.21", reg, T)],
        ),
        ic("aube install", "aube", "install", [F, F, F, T], 0, vec![]),
        ic("aube i --frozen-lockfile", "aube", "install", [F, F, T, T], 0, vec![]),
        ic("aube install --no-frozen-lockfile", "aube", "install", [F, F, F, T], 0, vec![]),
        ic("aube -C web --filter api install --frozen-lockfile=false", "aube", "install", [F, F, F, T], 0, vec![]),
        ic("aube ci", "aube", "ci", [F, F, T, T], 0, vec![]),
        ic("aube clean-install --ignore-scripts", "aube", "ci", [F, F, T, T], 0, vec![]),
        ic("aube ic", "aube", "ci", [F, F, T, T], 0, vec![]),
        ic("aube -r install", "aube", "install", [F, F, F, T], 0, vec![]),
        ic("aube recursive install --frozen-lockfile", "aube", "install", [F, F, T, T], 0, vec![]),
        ic("aube install-test", "aube", "install", [F, F, F, T], 0, vec![]),
        ic("aube install lodash", "aube", "install", [F, F, F, T], 0, vec![]),
        ic(
            "aube add -D --filter app vitest@1.0.0 typescript",
            "aube",
            "add",
            [F, F, F, F],
            0,
            vec![p("vitest@1.0.0", "vitest", "1.0.0", reg, T), p("typescript", "typescript", "", reg, F)],
        ),
        ic("aube a -E zod@3.22.4", "aube", "add", [F, F, F, F], 0, vec![p("zod@3.22.4", "zod", "3.22.4", reg, T)]),
        ic(
            "aube add -g cowsay@1.6.0",
            "aube",
            "add",
            [F, T, F, F],
            0,
            vec![p("cowsay@1.6.0", "cowsay", "1.6.0", reg, T)],
        ),
        ic(
            "aube add --allow-build=esbuild --registry https://r esbuild@0.21.0",
            "aube",
            "add",
            [F, F, F, F],
            0,
            vec![p("esbuild@0.21.0", "esbuild", "0.21.0", reg, T)],
        ),
        ic(
            "aube add --save-catalog-name react18 react@18.3.1",
            "aube",
            "add",
            [F, F, F, F],
            0,
            vec![p("react@18.3.1", "react", "18.3.1", reg, T)],
        ),
        ic(
            "aube add jsr:@std/collections@1.0.0 jsr:@std/path@^1 alias@npm:left-pad@1.3.0 npm:ms@2.1.3",
            "aube",
            "add",
            [F, F, F, F],
            0,
            vec![
                p("jsr:@std/collections@1.0.0", "@std/collections", "1.0.0", reg, T),
                p("jsr:@std/path@^1", "@std/path", "^1", reg, F),
                p("alias@npm:left-pad@1.3.0", "alias@npm:left-pad", "1.3.0", reg, T),
                p("npm:ms@2.1.3", "ms", "2.1.3", reg, T),
            ],
        ),
        ic(
            "aube add file:../local link:../linked https://r.example/pkg-1.0.0.tgz o/r#v1.0.0",
            "aube",
            "add",
            [F, F, F, F],
            0,
            vec![
                p("file:../local", "file:../local", "", path, F),
                p("link:../linked", "link:../linked", "", path, F),
                p("https://r.example/pkg-1.0.0.tgz", "https://r.example/pkg-1.0.0.tgz", "", url, F),
                p("o/r#v1.0.0", "o/r", "v1.0.0", git, T),
            ],
        ),
        ic(
            "aube dlx cowsay@1.6.0 hi",
            "aube",
            "dlx",
            [T, F, F, F],
            0,
            vec![p("cowsay@1.6.0", "cowsay", "1.6.0", reg, T)],
        ),
        ic(
            "aube dlx -p create-vite create-vite my-app",
            "aube",
            "dlx",
            [T, F, F, F],
            0,
            vec![p("create-vite", "create-vite", "", reg, F)],
        ),
        ic(
            "aube --filter app dlx --package typescript@5.4.2 tsc",
            "aube",
            "dlx",
            [T, F, F, F],
            0,
            vec![p("typescript@5.4.2", "typescript", "5.4.2", reg, T)],
        ),
        ic("aubx cowsay hi", "aubx", "run", [T, F, F, F], 0, vec![p("cowsay", "cowsay", "", reg, F)]),
        ic(
            "aubx -p create-vite@5.2.0 create-vite my-app",
            "aubx",
            "run",
            [T, F, F, F],
            0,
            vec![p("create-vite@5.2.0", "create-vite", "5.2.0", reg, T)],
        ),
        ic("aubx jsr:@std/cli", "aubx", "run", [T, F, F, F], 0, vec![p("jsr:@std/cli", "@std/cli", "", reg, F)]),
        ic("aube exec vitest", "", "", [F, F, F, F], 0, vec![]),
        ic("aube x tsc", "", "", [F, F, F, F], 0, vec![]),
        ic("aube run build", "", "", [F, F, F, F], 0, vec![]),
        ic("aubr build", "", "", [F, F, F, F], 0, vec![]),
        ic("aube build", "", "", [F, F, F, F], 0, vec![]),
        ic("aube --version", "", "", [F, F, F, F], 0, vec![]),
        // cargo
        ic("cargo install ripgrep", "cargo", "install", [F, F, F, F], 0, vec![p("ripgrep", "ripgrep", "", reg, F)]),
        ic(
            "cargo install --locked ripgrep --version 14.1.0",
            "cargo",
            "install",
            [F, F, T, F],
            0,
            vec![p("ripgrep", "ripgrep", "14.1.0", reg, T)],
        ),
        ic(
            "cargo install --version 14 ripgrep",
            "cargo",
            "install",
            [F, F, F, F],
            0,
            vec![p("ripgrep", "ripgrep", "14", reg, F)],
        ),
        ic(
            "cargo install ripgrep@14.1.0 fd-find",
            "cargo",
            "install",
            [F, F, F, F],
            0,
            vec![p("ripgrep@14.1.0", "ripgrep", "14.1.0", reg, T), p("fd-find", "fd-find", "", reg, F)],
        ),
        ic(
            "cargo install --git https://g/r --rev 0123abc",
            "cargo",
            "install",
            [F, F, F, F],
            0,
            vec![p("https://g/r", "https://g/r", "", git, T)],
        ),
        ic(
            "cargo install --git https://g/r --branch main tool",
            "cargo",
            "install",
            [F, F, F, F],
            0,
            vec![p("tool", "tool", "", git, F)],
        ),
        ic("cargo install --path . --force", "cargo", "install", [F, F, F, F], 0, vec![p(".", ".", "", path, F)]),
        ic(
            "cargo binstall -y cargo-deny@0.14.0",
            "cargo",
            "binstall",
            [F, F, F, F],
            0,
            vec![p("cargo-deny@0.14.0", "cargo-deny", "0.14.0", reg, T)],
        ),
        ic("cargo build --release", "", "", [F, F, F, F], 0, vec![]),
        // go
        ic(
            "go install example.com/m/cmd/t@v1.2.3",
            "go",
            "install",
            [F, F, F, F],
            0,
            vec![p("example.com/m/cmd/t@v1.2.3", "example.com/m/cmd/t", "v1.2.3", module, T)],
        ),
        ic(
            "go install example.com/m/cmd/t@v1.2.3-rc.1",
            "go",
            "install",
            [F, F, F, F],
            0,
            vec![p("example.com/m/cmd/t@v1.2.3-rc.1", "example.com/m/cmd/t", "v1.2.3-rc.1", module, T)],
        ),
        ic(
            "go install example.com/m/cmd/t@v1.2.3+incompatible",
            "go",
            "install",
            [F, F, F, F],
            0,
            vec![p("example.com/m/cmd/t@v1.2.3+incompatible", "example.com/m/cmd/t", "v1.2.3+incompatible", module, T)],
        ),
        ic(
            "go install example.com/m/cmd/t@v0.0.0-20240101120000-0123456789ab",
            "go",
            "install",
            [F, F, F, F],
            0,
            vec![p(
                "example.com/m/cmd/t@v0.0.0-20240101120000-0123456789ab",
                "example.com/m/cmd/t",
                "v0.0.0-20240101120000-0123456789ab",
                module,
                T,
            )],
        ),
        ic(
            "go install example.com/m/cmd/t@0123456789abcdef0123456789abcdef01234567",
            "go",
            "install",
            [F, F, F, F],
            0,
            vec![p(
                "example.com/m/cmd/t@0123456789abcdef0123456789abcdef01234567",
                "example.com/m/cmd/t",
                "0123456789abcdef0123456789abcdef01234567",
                module,
                T,
            )],
        ),
        ic(
            "go install example.com/m/cmd/t@v1",
            "go",
            "install",
            [F, F, F, F],
            0,
            vec![p("example.com/m/cmd/t@v1", "example.com/m/cmd/t", "v1", module, F)],
        ),
        ic(
            "go install example.com/m/cmd/t@v1.2",
            "go",
            "install",
            [F, F, F, F],
            0,
            vec![p("example.com/m/cmd/t@v1.2", "example.com/m/cmd/t", "v1.2", module, F)],
        ),
        ic(
            "go install example.com/m/cmd/t@latest",
            "go",
            "install",
            [F, F, F, F],
            0,
            vec![p("example.com/m/cmd/t@latest", "example.com/m/cmd/t", "latest", module, F)],
        ),
        ic(
            "go install example.com/m/cmd/t@upgrade",
            "go",
            "install",
            [F, F, F, F],
            0,
            vec![p("example.com/m/cmd/t@upgrade", "example.com/m/cmd/t", "upgrade", module, F)],
        ),
        ic(
            "go install example.com/m/cmd/t@patch",
            "go",
            "install",
            [F, F, F, F],
            0,
            vec![p("example.com/m/cmd/t@patch", "example.com/m/cmd/t", "patch", module, F)],
        ),
        ic(
            "go install example.com/m/cmd/t@master",
            "go",
            "install",
            [F, F, F, F],
            0,
            vec![p("example.com/m/cmd/t@master", "example.com/m/cmd/t", "master", module, F)],
        ),
        ic(
            "go install example.com/m/cmd/t@main",
            "go",
            "install",
            [F, F, F, F],
            0,
            vec![p("example.com/m/cmd/t@main", "example.com/m/cmd/t", "main", module, F)],
        ),
        ic(
            "go install example.com/m/cmd/t@v1.x",
            "go",
            "install",
            [F, F, F, F],
            0,
            vec![p("example.com/m/cmd/t@v1.x", "example.com/m/cmd/t", "v1.x", module, F)],
        ),
        ic(
            "go install example.com/m/cmd/t@none",
            "go",
            "install",
            [F, F, F, F],
            0,
            vec![p("example.com/m/cmd/t@none", "example.com/m/cmd/t", "none", module, F)],
        ),
        ic(
            "go install golang.org/x/tools/cmd/goimports@latest",
            "go",
            "install",
            [F, F, F, F],
            0,
            vec![p("golang.org/x/tools/cmd/goimports@latest", "golang.org/x/tools/cmd/goimports", "latest", module, F)],
        ),
        ic(
            "go install a.io/b@v1.2.3 c.io/d@0123456789ab e.io/f@master g.io/h",
            "go",
            "install",
            [F, F, F, F],
            0,
            vec![
                p("a.io/b@v1.2.3", "a.io/b", "v1.2.3", module, T),
                p("c.io/d@0123456789ab", "c.io/d", "0123456789ab", module, T),
                p("e.io/f@master", "e.io/f", "master", module, F),
                p("g.io/h", "g.io/h", "", module, F),
            ],
        ),
        ic("go install tool", "go", "install", [F, F, F, F], 0, vec![p("tool", "tool", "", module, T)]),
        ic(
            "go install std cmd all",
            "go",
            "install",
            [F, F, F, F],
            0,
            vec![p("std", "std", "", module, T), p("cmd", "cmd", "", module, T), p("all", "all", "", module, T)],
        ),
        ic("go get tool", "go", "get", [F, F, F, F], 0, vec![p("tool", "tool", "", module, F)]),
        ic("go get all", "go", "get", [F, F, F, F], 0, vec![p("all", "all", "", module, F)]),
        ic(
            "go install example.com/tool",
            "go",
            "install",
            [F, F, F, F],
            0,
            vec![p("example.com/tool", "example.com/tool", "", module, F)],
        ),
        ic(
            "go install ./cmd/x ./...",
            "go",
            "install",
            [F, F, F, F],
            0,
            vec![p("./cmd/x", "./cmd/x", "", path, F), p("./...", "./...", "", path, F)],
        ),
        ic("go get -u a.io/b", "go", "get", [F, F, F, F], 0, vec![p("a.io/b", "a.io/b", "", module, F)]),
        ic("go build ./... && go test ./...", "", "", [F, F, F, F], 0, vec![]),
        // gem
        ic("gem install bundler", "gem", "install", [F, F, F, F], 0, vec![p("bundler", "bundler", "", reg, F)]),
        ic(
            "gem install bundler -v 2.5.3",
            "gem",
            "install",
            [F, F, F, F],
            0,
            vec![p("bundler", "bundler", "2.5.3", reg, T)],
        ),
        ic(
            "gem install rake --version '~> 13'",
            "gem",
            "install",
            [F, F, F, F],
            0,
            vec![p("rake", "rake", "~> 13", reg, F)],
        ),
        ic(
            "gem install a:1.0 ./b.gem",
            "gem",
            "install",
            [F, F, F, F],
            0,
            vec![p("a:1.0", "a", "1.0", reg, T), p("./b.gem", "./b.gem", "", path, F)],
        ),
        // apt, brew
        ic(
            "sudo apt-get install -y --no-install-recommends curl=7.88 git",
            "apt",
            "install",
            [F, F, F, F],
            0,
            vec![p("curl=7.88", "curl", "7.88", reg, T), p("git", "git", "", reg, F)],
        ),
        ic(
            "apt install -t bookworm-backports foo ./x.deb",
            "apt",
            "install",
            [F, F, F, F],
            0,
            vec![p("foo", "foo", "", reg, F), p("./x.deb", "./x.deb", "", path, F)],
        ),
        ic("apt-get update", "", "", [F, F, F, F], 0, vec![]),
        ic("apt-get remove -y foo", "", "", [F, F, F, F], 0, vec![]),
        ic(
            "brew install jq python@3.12 ./x.rb",
            "brew",
            "install",
            [F, F, F, F],
            0,
            vec![
                p("jq", "jq", "", reg, F),
                p("python@3.12", "python", "3.12", reg, T),
                p("./x.rb", "./x.rb", "", path, F),
            ],
        ),
        ic("brew update", "", "", [F, F, F, F], 0, vec![]),
        // not installs
        ic("echo pip install x", "", "", [F, F, F, F], 0, vec![]),
        ic("mise install node", "", "", [F, F, F, F], 0, vec![]),
    ];
    for tc in tests {
        let s = must_analyze(tc.src);
        let inst = s.commands.iter().rev().find_map(|c| c.installs());
        if tc.tool.is_empty() {
            assert!(inst.is_none(), "{:?}: not an install, got {inst:?}", tc.src);
            continue;
        }
        let inst = inst.unwrap_or_else(|| panic!("{:?}: no install", tc.src));
        let [run, global, locked, manifest] = tc.flags;
        assert!(
            inst.tool == tc.tool
                && inst.verb == tc.verb
                && inst.run == run
                && inst.global == global
                && inst.locked == locked
                && inst.from_manifest == manifest
                && inst.requirements.len() == tc.reqs,
            "{:?}: {inst:?}",
            tc.src
        );
        let got: Vec<Pkg> = inst
            .packages
            .iter()
            .map(|x| (x.spec.as_str(), x.name.as_str(), x.version.as_str(), x.kind, x.pinned))
            .map(|(a, b, c, d, e)| {
                // the borrowed strings live as long as the script; compare by value
                (leak(a), leak(b), leak(c), d, e)
            })
            .collect();
        for x in &inst.packages {
            assert_eq!(x.local, x.kind == KIND_PATH, "{}: local={} for kind {}", x.spec, x.local, x.kind);
            assert!(!x.word.value.is_empty(), "{}: no word", x.spec);
        }
        assert_eq!(got, tc.pkgs, "{:?}", tc.src);
    }
}

fn leak(s: &str) -> &'static str {
    Box::leak(s.to_string().into_boxed_str())
}

#[test]
fn package_dynamic() {
    let s = must_analyze("pip install \"a==${{ x }}\" b \"$C\"");
    let pk = &s.commands[0].installs().unwrap().packages;
    assert!(pk[0].dynamic && !pk[1].dynamic && pk[2].dynamic);
}

#[test]
fn publishes() {
    let tests: &[(&str, &str, &str, &str, bool, &str)] = &[
        ("twine upload dist/*", "twine", "upload", "package", false, ""),
        (
            "python3 -m twine upload --repository-url https://test.pypi.org/legacy/ dist/*",
            "twine",
            "upload",
            "package",
            false,
            "https://test.pypi.org/legacy/",
        ),
        ("twine upload -r testpypi d/*", "twine", "upload", "package", false, "testpypi"),
        ("twine check dist/*", "", "", "", false, ""),
        ("cargo publish", "cargo", "publish", "package", false, ""),
        ("cargo publish --dry-run --registry my", "cargo", "publish", "package", true, "my"),
        ("cargo build", "", "", "", false, ""),
        ("npm publish --provenance", "npm", "publish", "package", false, ""),
        ("npm publish --dry-run --registry=https://r", "npm", "publish", "package", true, "https://r"),
        ("npm pack", "", "", "", false, ""),
        ("pnpm publish --dry-run", "pnpm", "publish", "package", true, ""),
        ("poetry publish -n", "poetry", "publish", "package", false, ""),
        ("gh release create v1 -n notes", "gh", "release create", "release", false, ""),
        ("yarn npm publish", "yarn", "npm publish", "package", false, ""),
        ("yarn publish", "yarn", "publish", "package", false, ""),
        ("bun publish", "bun", "publish", "package", false, ""),
        ("aube publish --provenance", "aube", "publish", "package", false, ""),
        (
            "aube publish --dry-run --registry https://r.example",
            "aube",
            "publish",
            "package",
            true,
            "https://r.example",
        ),
        ("aube -F '@acme/*' publish --tag next --access public", "aube", "publish", "package", false, ""),
        ("aube recursive publish --access public", "aube", "publish", "package", false, ""),
        ("aube multi publish --dry-run", "aube", "publish", "package", true, ""),
        ("aube m publish", "aube", "publish", "package", false, ""),
        ("aube recursive pack", "", "", "", false, ""),
        ("aube recursive", "", "", "", false, ""),
        ("aube pack", "", "", "", false, ""),
        ("aube dist-tag add pkg@1.0.0 stable", "", "", "", false, ""),
        ("gem push a.gem", "gem", "push", "package", false, ""),
        ("uv publish", "uv", "publish", "package", false, ""),
        ("poetry publish --build", "poetry", "publish", "package", false, ""),
        ("gh release create v1 d/*", "gh", "release create", "release", false, ""),
        ("gh release upload v1 d/*", "gh", "release upload", "release", false, ""),
        ("gh -R o/r release create v1", "gh", "release create", "release", false, ""),
        ("gh release view v1", "", "", "", false, ""),
        ("gh pr create", "", "", "", false, ""),
        ("echo cargo publish", "", "", "", false, ""),
        ("sudo npm publish", "npm", "publish", "package", false, ""),
    ];
    for &(src, tool, verb, kind, dry, registry) in tests {
        let s = must_analyze(src);
        let p = s.commands.last().unwrap().publishes();
        if tool.is_empty() {
            assert!(p.is_none(), "{src:?}: unexpected {p:?}");
            continue;
        }
        let p = p.unwrap_or_else(|| panic!("{src:?}: no publish"));
        let reg = p.registry.as_ref().map_or("", |r| r.value.as_str());
        assert!(
            p.tool == tool && p.verb == verb && p.kind == kind && p.dry_run == dry && reg == registry,
            "{src:?}: {p:?} registry={reg:?}"
        );
    }
}

#[test]
fn shell_pipes() {
    let tests: &[(&str, &[&str])] = &[
        ("curl -fsSL https://x/i.sh | sh", &["pipe:curl>sh https://x/i.sh"]),
        ("curl -fsSL https://x/i.sh | bash", &["pipe:curl>bash https://x/i.sh"]),
        ("curl -sSf https://sh.rustup.rs | sh -s -- -y", &["pipe:curl>sh https://sh.rustup.rs"]),
        ("wget -qO- https://x/i.sh | sudo bash", &["pipe:wget>bash https://x/i.sh"]),
        ("wget -O - https://x/i.sh | /bin/sh -", &["pipe:wget>sh https://x/i.sh"]),
        ("curl --proto '=https' -H 'A: b' -o /dev/null https://x | sh", &["pipe:curl>sh https://x"]),
        ("curl --url https://x/u | sh", &["pipe:curl>sh https://x/u"]),
        ("curl -fsSL https://x | tee f | sh", &["pipe:curl>sh https://x"]),
        ("curl https://x | sudo -E bash -e", &["pipe:curl>bash https://x"]),
        ("curl -fsSL ${{ inputs.url }} | sh", &["pipe:curl>sh ${{ inputs.url }}"]),
        ("bash <(curl -fsSL https://x/i.sh)", &["subst:curl>bash https://x/i.sh"]),
        ("sh -c \"$(curl -fsSL https://x/i.sh)\"", &["subst:curl>sh https://x/i.sh"]),
        ("eval \"$(curl -fsSL https://x/e.sh)\"", &["subst:curl>eval https://x/e.sh"]),
        ("source <(curl -s https://x/e.sh)", &["subst:curl>source https://x/e.sh"]),
        ("curl https://x | sh\nwget -qO- https://y | bash", &["pipe:curl>sh https://x", "pipe:wget>bash https://y"]),
        ("curl -fsSL https://x/i.sh | busybox sh", &["pipe:curl>busybox https://x/i.sh"]),
        ("curl -fsSL https://x/i.sh | busybox ash -s", &["pipe:curl>busybox https://x/i.sh"]),
        ("curl -fsSL https://x/i.sh | sudo busybox bash -", &["pipe:curl>busybox https://x/i.sh"]),
        ("curl -fsSL https://x/i.sh | toybox sh", &["pipe:curl>toybox https://x/i.sh"]),
        ("curl -fsSL https://x/i.sh | env sh", &["pipe:curl>sh https://x/i.sh"]),
        ("curl -fsSL https://x/i.sh | env A=1 bash", &["pipe:curl>bash https://x/i.sh"]),
        ("curl -fsSL https://x/i.sh | sudo sh", &["pipe:curl>sh https://x/i.sh"]),
        ("curl -fsSL https://x/i.sh | sudo -E bash", &["pipe:curl>bash https://x/i.sh"]),
        ("curl -fsSL https://x/i.sh | exec sh", &["pipe:curl>sh https://x/i.sh"]),
        ("curl -fsSL https://x/i.sh | nice sh", &["pipe:curl>sh https://x/i.sh"]),
        ("curl -fsSL https://x/i.sh | nice -n 5 sh", &["pipe:curl>sh https://x/i.sh"]),
        // not reported
        ("curl https://x | xargs sh", &[]), // xargs hands the output to sh as arguments (file names), not as a script
        ("curl https://x | busybox cat", &[]),
        ("curl https://x | busybox sh script.sh", &[]),
        ("curl https://x | busybox sh -c 'cat'", &[]),
        ("curl https://x | busybox", &[]),
        ("curl https://x | jq .", &[]),
        ("curl https://x | bash script.sh", &[]),
        ("curl https://x | sh -c 'cat'", &[]),
        ("curl -o i.sh https://x && sh i.sh", &[]),
        ("curl https://x -o i.sh; bash i.sh", &[]),
        ("sh -c \"$(date)\"", &[]),
        ("bash script.sh $(curl -s https://x)", &[]),
        ("echo curl https://x | sh", &[]),
        ("sh <(echo hi)", &[]),
        ("sh | curl https://x", &[]),
    ];
    for &(src, want) in tests {
        let s = must_analyze(src);
        let got: Vec<String> = s
            .shell_pipes()
            .iter()
            .map(|p| {
                format!(
                    "{}:{}>{} {}",
                    p.form,
                    s.commands[p.downloader].name,
                    s.commands[p.shell].name,
                    p.url.as_ref().map_or("", |u| u.value.as_str())
                )
            })
            .collect();
        assert_eq!(got, want, "{src:?}");
    }
}

#[test]
fn positions() {
    let lit = Origin { line: 10, col: 14, literal: true, indent: 10, ..Default::default() };
    let s = must_analyze("echo a\n  pip install x >> $GITHUB_ENV\n");
    let r = &s.redirects[0];
    assert_eq!(s.position(&lit, r.loc.offset), Position { line: 12, col: 10 + 17, exact: true }, "literal");
    assert_eq!(s.position(&lit, 0), Position { line: 11, col: 11, exact: true }, "literal first");
    assert_eq!(lit.map(r.loc.line, r.loc.col), Position { line: 12, col: 27, exact: true }, "map");
    // literal block with unknown indentation: the line is right, the column is not claimed to be
    let got = Origin { line: 10, col: 14, literal: true, ..Default::default() }.map(2, 3);
    assert!(!got.exact && got.line == 12, "unknown indent: {got:?}");
    // single-line plain and quoted scalars
    let one = must_analyze("pip install x");
    assert_eq!(
        one.position(&Origin { line: 5, col: 12, ..Default::default() }, 4),
        Position { line: 5, col: 16, exact: false }
    );
    assert_eq!(
        one.position(&Origin { line: 5, col: 12, quoted: true, ..Default::default() }, 4),
        Position { line: 5, col: 17, exact: false }
    );
    // folded and multi-line plain: approximate by construction, lines follow the value
    let got = s.position(&Origin { line: 5, col: 12, ..Default::default() }, r.loc.offset);
    assert!(got.line == 6 && !got.exact, "folded: {got:?}");
    // columns count characters
    let u = must_analyze("echo ✓✓ >> $GITHUB_ENV");
    assert_eq!(u.redirects[0].loc.col, 9, "rune column");
    // multi-line expressions keep the lines of the following commands
    let m = must_analyze("echo ${{\n a\n}}\necho >> $GITHUB_ENV");
    let r = &m.redirects[0];
    assert!(r.loc.line == 4 && m.position(&lit, r.loc.offset).line == 14);
    // out of range offsets do not panic
    let _ = s.position(&lit, 1 << 30);
    // Locate wins when it knows the offset
    let locate = |off: usize| (off < 3).then_some((7, off + 1));
    let o = Origin { locate: Some(&locate), ..lit };
    assert_eq!(s.position(&o, 2), Position { line: 7, col: 3, exact: true });
    assert_eq!(s.position(&o, 0), Position { line: 7, col: 1, exact: true });
    // and the estimate is used when it does not
    assert_eq!(s.position(&o, 7), s.position(&lit, 7));
}

#[test]
fn loc_offsets() {
    let src = "echo   ${{ a }}  foo\nbar \"b z\"\n";
    let s = must_analyze(src);
    for c in &s.commands {
        for w in &c.words {
            assert_eq!(&src[w.loc.offset..w.loc.end], w.raw);
        }
    }
    let c = &s.commands[0];
    assert_eq!(&src[c.loc.offset..c.loc.end], "echo   ${{ a }}  foo");
    let e = &s.exprs[0];
    assert!(&src[e.loc.offset..e.loc.end] == "${{ a }}" && e.raw == "${{ a }}");
}

#[test]
fn crlf() {
    let s = must_analyze("echo a >> $GITHUB_ENV\r\nnpm i x\r\n");
    assert!(s.writes_to(&["GITHUB_ENV"]).len() == 1 && s.commands[1].installs().is_some(), "CRLF not understood");
}

#[test]
fn flag_cluster_ending_in_value_flag() {
    let s = must_analyze("pip install -qr req.txt pkg");
    let c = &s.commands[0];
    for n in ["-q", "-r"] {
        assert!(c.has_flag(&[n]), "-qr has no {n}");
    }
    assert_eq!(values(&c.flag_values(&["-r"])), ["req.txt"]);
    assert!(c.flag_values(&["-q"]).is_empty());
    assert_eq!(values(&c.positional), ["install", "pkg"]);
    // `sh -ec "..."`: the script is the value of -c
    let s = must_analyze("bash -ec 'echo hi'");
    assert!(s.commands[0].has_flag(&["-e"]) && s.commands[0].has_flag(&["-c"]));
}

#[test]
fn node_install_flags() {
    for (script, global, locked) in [
        ("npm install --location global typescript", true, false),
        ("npm install --location=global typescript", true, false),
        ("npm install --location project typescript", false, false),
        ("pnpm install --prefer-frozen-lockfile=false", false, false),
        ("pnpm install --frozen-lockfile", false, true),
    ] {
        let s = must_analyze(script);
        let inst = s.commands[0].installs().unwrap_or_else(|| panic!("{script:?} is not an install"));
        assert!(inst.global == global && inst.locked == locked, "{script:?}: {inst:?}");
        if global {
            assert!(inst.packages.len() == 1 && inst.packages[0].name == "typescript", "{script:?}");
        }
    }
}

#[test]
fn ref_pinned_refs() {
    for (r, want) in [
        ("0123abcd", true),
        ("v1.2.3", true),
        ("1.2.3-rc.1", true),
        ("v2.0", true),
        ("v1", false), // moving major tag
        ("2024-release", false),
        ("v1-nightly", false),
        ("main", false),
        ("release/v1.2.3", false),
        ("1.0-nightly", true), // looks like a version, so it is taken as one
        ("1.2.3-alpha-1", true),
        ("v1.2.3-rc.1+b.5", true),
        ("1.2.3+build.5", true),
    ] {
        assert_eq!(ref_pinned(r), want, "ref_pinned({r:?})");
    }
}

#[test]
fn expressions_inside_expansions() {
    for script in [
        "echo \"x=${A:-${{ github.head_ref }}}\" >> $GITHUB_ENV",
        "echo \"x=$(echo ${{ github.head_ref }})\" >> $GITHUB_ENV",
        "echo \"x=$((${{ github.run_number }} + 1))\" >> $GITHUB_ENV",
        "cat <(echo ${{ github.head_ref }}) >> $GITHUB_ENV",
    ] {
        let s = must_analyze(script);
        assert!(s.commands.iter().any(|c| c.args.iter().any(|a| !a.exprs.is_empty())), "no word of {script:?}");
        let ws = s.writes_to(&["GITHUB_ENV"]);
        assert!(ws.len() == 1 && !ws[0].exprs.is_empty(), "writes_to of {script:?}: {ws:?}");
    }
}

#[test]
fn pipeline_tested() {
    for (src, want) in [
        ("a | b", vec![false]),
        ("if a | b; then c; fi", vec![true]),
        ("if x; then y; elif a | b; then c; fi", vec![true]),
        ("while a | b; do c; done", vec![true]),
        ("until a | b; do c; done", vec![true]),
        ("a | b || true", vec![true]),
        ("c && a | b", vec![false]),
        ("c && a | b && d", vec![true]),
        ("a | b && c | d", vec![true, false]),
        ("if x; then a | b; fi", vec![false]),
        ("! a | b", vec![true]),
        ("for i in 1; do a | b; done", vec![false]),
    ] {
        let s = must_analyze(src);
        let got: Vec<bool> = s.pipelines.iter().map(|p| p.tested).collect();
        assert_eq!(got, want, "{src:?}");
    }
}

#[test]
fn command_tested() {
    for (src, want) in [
        ("a", vec![]),
        ("a || b", vec!["a"]),
        ("a && b", vec!["a"]),
        ("a && b || c", vec!["a", "b"]),
        ("if a; then b; fi", vec!["a"]),
        ("while a; do b; done", vec!["a"]),
        ("! a", vec!["a"]),
        ("{ a; b; } || c", vec!["a", "b"]),
        ("( a; b ) && c", vec!["a", "b"]),
        ("{ a || true; b; } | c", vec!["a"]),
        ("for i in 1; do a; done", vec![]),
    ] {
        let s = must_analyze(src);
        let got: BTreeSet<&str> = s.commands.iter().filter(|c| c.tested).map(|c| c.name.as_str()).collect();
        assert_eq!(got, want.into_iter().collect(), "{src:?}");
    }
}

/// The value of an assignment which is a statement of its own has the commands of its substitutions as well.
#[test]
fn substitutions_in_plain_assignments() {
    let s = must_analyze("dir=\"$(mktemp -d \"$RUNNER_TEMP/x.XXXXXX\")\"; export OUT=$(date); A=1");
    let got: Vec<String> = s
        .assignments
        .iter()
        .map(|a| {
            let names: Vec<&str> =
                a.value.as_ref().unwrap().subs.iter().map(|&c| s.commands[c].name.as_str()).collect();
            format!("{}={}", a.name, names.join(","))
        })
        .collect();
    assert_eq!(got, ["dir=mktemp", "OUT=date", "A="]);
}

/// A script with CRLF line ends must mean the same as the one with LF: continuations and heredoc delimiters keep
/// working, and every position is exact in the original text.
#[test]
fn crlf_scripts_are_analyzed_like_lf() {
    let scripts = BTreeMap::from([
        ("continuation", "pip install \\\nrequests==1 \\\n  flask\nnpm i foo\n"),
        ("heredoc", "cat <<EOF >> $GITHUB_ENV\nA=1\nEOF\nnpm i foo\n"),
        ("quoted heredoc", "cat <<'EOF' > f\n$x\nEOF\npip install a\n"),
        ("dash heredoc", "cat <<-EOF\n\tbody\n\tEOF\npip install a\n"),
        ("multi-line quote", "echo 'a\nb' && npm i foo\nnpm i bar\n"),
        ("comment", "# first\nnpm i foo # trailing\n# last\nnpm i bar\n"),
        ("pipe download", "curl -fsSL https://x/i.sh |\n  sh\n"),
        ("expression", "echo ${{ github.ref }}\nnpm i ${{ inputs.pkg }}\n"),
        ("multi-line expr", "echo ${{ format('{0}',\n github.ref) }}\nnpm i foo\n"),
        ("no final newline", "npm i foo\npip install bar"),
    ]);
    for (name, lf) in scripts {
        let crlf = lf.replace('\n', "\r\n");
        let (a, b) = (must_analyze(lf), must_analyze(&crlf));
        assert_eq!(a.commands.len(), b.commands.len(), "{name}");
        for (i, (ca, cb)) in a.commands.iter().zip(&b.commands).enumerate() {
            assert!(
                ca.name == cb.name && ca.tool == cb.tool && ca.positional.len() == cb.positional.len(),
                "{name}: command {i}"
            );
            // The offset in the CRLF text is the one in the LF text plus one for each line end before it
            let want = ca.loc.offset + lf[..ca.loc.offset].matches('\n').count();
            assert!(
                cb.loc.offset == want && cb.loc.line == ca.loc.line && cb.loc.col == ca.loc.col,
                "{name}: command {i}: position {:?}, LF has {:?} (want offset {want})",
                cb.loc,
                ca.loc
            );
            let got = &crlf[cb.loc.offset..cb.loc.end];
            assert!(got.starts_with(&ca.name) && !got.ends_with('\r'), "{name}: command {i}: text {got:?}");
            for (j, (pa, pb)) in ca.positional.iter().zip(&cb.positional).enumerate() {
                assert!(
                    pa.value == pb.value.replace("\r\n", "\n")
                        && pb.loc.line == pa.loc.line
                        && pb.loc.col == pa.loc.col,
                    "{name}: command {i} word {j}"
                );
                let got = &crlf[pb.loc.offset..pb.loc.end];
                assert!(!got.contains('\r') || pa.raw.contains('\n'), "{name}: command {i} word {j}: text {got:?}");
            }
        }
        assert!(a.shell_pipes().len() == b.shell_pipes().len() && a.redirects.len() == b.redirects.len(), "{name}");
        for (i, (ra, rb)) in a.redirects.iter().zip(&b.redirects).enumerate() {
            assert_eq!(
                &crlf[rb.loc.offset..rb.loc.end],
                lf[ra.loc.offset..ra.loc.end].replace('\n', "\r\n"),
                "{name}: redirect {i}"
            );
        }
    }
    // The pipe into a shell is still found, and a heredoc written to GITHUB_ENV keeps its delimiter
    let s = must_analyze("curl -fsSL https://x/i.sh | \\\r\n  sh\r\n");
    assert_eq!(s.shell_pipes().len(), 1, "continuation after a pipe");
}

#[test]
fn command_tested_kinds() {
    for (src, name, tested, and_only, loop_cond) in [
        ("a && b", "a", true, true, false),
        ("a || b", "a", true, false, false),
        ("if a; then b; fi", "a", true, false, false),
        ("while a; do b; done", "a", true, false, true),
        ("until a; do b; done", "a", true, false, true),
        ("! a", "a", true, false, false),
        ("{ a && b; } || c", "a", true, false, false),
        ("{ a && b; }", "a", true, true, false),
        ("a && b", "b", false, false, false),
    ] {
        let s = must_analyze(src);
        for c in s.commands.iter().filter(|c| c.name == name) {
            assert!(
                c.tested == tested && c.and_only == and_only && c.loop_cond == loop_cond,
                "{src:?}: {name} tested={} and_only={} loop_cond={}",
                c.tested,
                c.and_only,
                c.loop_cond
            );
        }
    }
}

fn last_command(script: &str) -> Command {
    let s = must_analyze(script);
    s.commands.last().unwrap_or_else(|| panic!("no command in {script:?}")).clone()
}

#[test]
fn shell_string() {
    for (script, shell, str) in [
        ("bash -c \"echo $X\"", "bash", "echo $X"),
        ("sh -c 'echo hi'", "sh", "echo hi"),
        ("bash -ec \"echo $X\"", "bash", "echo $X"),
        ("bash -lc \"echo $X\"", "bash", "echo $X"),
        ("bash --noprofile --norc -eo pipefail -c \"echo $X\"", "bash", "echo $X"),
        ("sudo -u root bash -c \"echo $X\"", "bash", "echo $X"),
        ("docker run --rm alpine sh -c \"echo $X\"", "sh", "echo $X"),
        ("xargs -I{} sh -c 'echo {}'", "sh", "echo {}"),
        ("/bin/bash -c \"$CMD\"", "bash", "$CMD"),
        ("bash script.sh -c", "", ""),
        ("bash -e script.sh", "", ""),
        ("busybox sh -c \"echo $X\"", "sh", "echo $X"),
        ("busybox ash -c \"$CMD\"", "ash", "$CMD"),
        ("toybox sh -c \"echo $X\"", "sh", "echo $X"),
        ("sudo busybox sh -c \"echo $X\"", "sh", "echo $X"),
        ("busybox cat -c x", "", ""),
        ("busybox sh script.sh", "", ""),
        ("busybox -c x", "", ""),
        ("toybox -c x", "", ""),
        ("echo busybox sh -c x", "", ""),
        ("bash", "", ""),
        ("echo bash -c hi", "", ""), // echo prints its words
        ("git commit -m \"bash\"", "", ""),
    ] {
        let got = last_command(script).shell_string();
        let got = got.as_ref().map_or(("", ""), |(s, w)| (s.as_str(), w.value.as_str()));
        assert_eq!(got, (shell, str), "{script:?}");
    }
}

#[test]
fn inline_code() {
    for (script, interp, code) in [
        ("python3 -c \"print(1)\"", "python", "print(1)"),
        ("python -Bc \"print(1)\"", "python", "print(1)"),
        ("python3.11 -c 'x'", "python", "x"),
        ("node -e \"console.log(1)\"", "node", "console.log(1)"),
        ("node --eval=\"x\"", "node", "--eval=x"),
        ("perl -pe 's/a/b/'", "perl", "s/a/b/"),
        ("ruby -e \"puts 1\"", "ruby", "puts 1"),
        ("php -r \"echo 1;\"", "php", "echo 1;"),
        ("pwsh -Command \"Get-Date\"", "pwsh", "Get-Date"),
        ("python3 script.py -c x", "python", "x"), // scripts can have options named -c: the rules judge the text
        ("python3 script.py", "", ""),
        ("node app.js", "", ""),
        ("echo python -c x", "", ""),
    ] {
        let got = last_command(script).inline_code();
        let got = got.as_ref().map_or(("", ""), |(i, w)| (*i, w.value.as_str()));
        assert_eq!(got, (interp, code), "{script:?}");
    }
}

#[test]
fn replace_string() {
    for (script, want) in [
        ("xargs -I{} echo {}", "{}"),
        ("xargs -I % echo %", "%"),
        ("xargs -i echo {}", "{}"),
        ("xargs --replace=@ echo @", "@"),
        ("xargs --replace echo {}", "{}"),
        ("xargs -n1 echo", ""),
        ("echo -I{}", ""),
    ] {
        assert_eq!(last_command(script).replace_string(), want, "{script:?}");
    }
}

#[test]
fn reads_stdin_and_is_shell() {
    for (script, shell, stdin) in [
        ("bash", true, true),
        ("bash -s", true, true),
        ("sh -", true, true),
        ("bash script.sh", true, false),
        ("bash -c \"x\"", true, false),
        ("source /dev/stdin", false, true),
        ("busybox sh", true, true),
        ("busybox ash -s", true, true),
        ("toybox sh", true, true),
        ("busybox sh -c \"x\"", true, false),
        ("busybox sh script.sh", true, false),
        ("busybox cat", false, false),
        ("busybox", false, false),
        ("toybox cat", false, false),
        ("echo hi", false, false),
    ] {
        let c = last_command(script);
        assert_eq!((c.is_shell(), c.reads_stdin()), (shell, stdin), "{script:?}");
    }
}

#[test]
fn guards() {
    for (what, script, want) in [
        ("bare test", r#"[[ "$v" =~ ^[a-z]+$ ]]"#, 1),
        ("bare negated test", r#"[[ ! "$v" =~ ^[a-z]+$ ]]"#, 0),
        ("bare test with set +e", "set +e\n[[ \"$v\" =~ ^[a-z]+$ ]]", 0),
        ("or exit", r#"[[ "$v" =~ ^[a-z]+$ ]] || exit 1"#, 1),
        ("or exit in a group", r#"[[ "$v" =~ ^[a-z]+$ ]] || { echo bad; exit 1; }"#, 1),
        ("or exit in a subshell", r#"[[ "$v" =~ ^[a-z]+$ ]] || (exit 1)"#, 0),
        ("or echo", r#"[[ "$v" =~ ^[a-z]+$ ]] || echo bad"#, 0),
        ("and exit", r#"[[ "$v" =~ ^[a-z]+$ ]] && exit 1"#, 0),
        ("negated and exit", r#"[[ ! "$v" =~ ^[a-z]+$ ]] && exit 1"#, 1),
        ("negated or exit", r#"[[ ! "$v" =~ ^[a-z]+$ ]] || exit 1"#, 0),
        ("if then exit", "if [[ \"$v\" =~ ^[a-z]+$ ]]; then exit 1; fi", 0),
        ("negated if then exit", "if [[ ! \"$v\" =~ ^[a-z]+$ ]]; then exit 1; fi", 1),
        ("if else exit", "if [[ \"$v\" =~ ^[a-z]+$ ]]; then :; else exit 1; fi", 1),
        ("quoted pattern is no regex", r#"[[ "$v" =~ "^a$" ]] || exit 1"#, 0),
        ("equality", r#"[[ "$v" == "stable" ]] || exit 1"#, 1),
        ("inequality", r#"[[ "$v" != "stable" ]] && exit 1"#, 1),
        ("glob equality", r#"[[ "$v" == st* ]] || exit 1"#, 0),
        ("case with default exit", "case \"$v\" in\n a|b) ;;\n *) exit 1 ;;\nesac", 1),
        ("case without default", "case \"$v\" in\n a|b) ;;\nesac", 0),
        ("case with glob", "case \"$v\" in\n a*) ;;\n *) exit 1 ;;\nesac", 0),
        ("inside an if", "if [ -n \"$CI\" ]; then\n[[ \"$v\" =~ ^[a-z]+$ ]] || exit 1\nfi", 1),
        ("inside an else", "if [ -n \"$CI\" ]; then :; else\n[[ \"$v\" =~ ^[a-z]+$ ]] || exit 1\nfi", 1),
        ("bare test inside an if", "if [ -n \"$CI\" ]; then\n[[ \"$v\" =~ ^[a-z]+$ ]]\nfi", 0),
        ("inside a loop", "for i in 1; do\n[[ \"$v\" =~ ^[a-z]+$ ]] || exit 1\ndone", 0),
        ("inside a function", "f() {\n[[ \"$v\" =~ ^[a-z]+$ ]] || exit 1\n}", 0),
        ("inside an if in a pipeline", "if [ -n \"$CI\" ]; then\n[[ \"$v\" =~ ^[a-z]+$ ]] || exit 1\nfi | cat", 0),
        ("two variables", r#"[[ "$v$w" =~ ^[a-z]+$ ]] || exit 1"#, 0),
        ("background", r#"[[ "$v" =~ ^[a-z]+$ ]] || exit 1 &"#, 0),
    ] {
        assert_eq!(must_analyze(script).guards.len(), want, "{what}");
    }
}

#[test]
fn cond() {
    let s = must_analyze(
        "A=1\nif x; then B=1; fi\nfor i in 1; do C=1; done\nx && D=1\nf() { E=1; }\n(F=1)\nG=$(H=1)\nx | read I",
    );
    let want = BTreeMap::from([
        ("A", false),
        ("B", true),
        ("C", true),
        ("D", true),
        ("E", true),
        ("F", true),
        ("G", false),
        ("H", true),
    ]);
    for a in &s.assignments {
        if let Some(&w) = want.get(a.name.as_str()) {
            assert_eq!(a.cond, w, "{}", a.name);
        }
    }
    assert!(s.for_vars.len() == 1 && s.for_vars[0].name == "i", "{:?}", s.for_vars);
}

#[test]
fn totals() {
    for (what, script, want) in [
        ("case with default", "case $x in\n a) V=1 ;;\n *) V=2 ;;\nesac", 1),
        ("case with default that leaves", "case $x in\n a) V=1 ;;\n *) exit 1 ;;\nesac", 1),
        ("case without default", "case $x in\n a) V=1 ;;\nesac", 0),
        ("case with a branch that does not set it", "case $x in\n a) V=1 ;;\n *) echo ;;\nesac", 0),
        ("if else", "if x; then V=1; else V=2; fi", 1),
        ("if without else", "if x; then V=1; fi", 0),
        ("if elif else", "if x; then V=1; elif y; then V=2; else V=3; fi", 1),
        ("if elif", "if x; then V=1; elif y; then V=2; fi", 0),
        ("append", "if x; then V+=1; else V+=2; fi", 0),
    ] {
        assert_eq!(must_analyze(script).totals.len(), want, "{what}");
    }
}

#[test]
fn syntax_errors() {
    for (name, script, want, offset) in [
        ("unclosed double quote", "echo \"a\n", "reached EOF without closing quote", 5),
        ("unclosed single quote", "echo 'a\n", "reached EOF without closing quote", 5),
        ("if without fi", "echo a\nif true; then\n  echo b\n", "`if` statement must end with `fi`", 7),
        ("stray fi", "echo a\nfi\n", "`fi` can only be used to end an `if`", 7),
        ("then outside an if", "then\n", "`then` can only be used in an `if`", 0),
        ("do outside a loop", "do\n", "`do` can only be used in a loop", 0),
        ("stray done", "done\n", "`done` can only be used to end a loop", 0),
        ("for without done", "for i in 1 2; do\n  echo $i\n", "`for` statement must end with `done`", 0),
        ("case without esac", "case $x in\n  a) echo a ;;\n", "`case` statement must end with `esac`", 0),
        ("then without statement", "if true; then\nfi\n", "`then` must be followed by a statement list", 9),
        ("unclosed command substitution", "x=$(echo a\n", "reached EOF without matching `$(` with `)`", 2),
        ("unclosed subshell", "(echo a\n", "reached EOF without matching `(` with `)`", 0),
        ("unclosed brace group", "{ echo a\n", "reached EOF without matching `{` with `}`", 0),
        ("unclosed test", "[[ -n $x\n", "reached EOF without matching `[[` with `]]`", 0),
        ("pipe without command", "echo a |\n", "`|` must be followed by a statement", 7),
        ("redirect without word", "echo a >\n", "`>` must be followed by a word", 7),
        ("before a here-document", "if true; then\ncat <<EOF\nx\nEOF\n", "`if` statement must end with `fi`", 0),
    ] {
        let p = syntax_error(script).unwrap_or_else(|| panic!("{name}: want an error for {script:?}"));
        assert!(p.text.contains(want), "{name}: text = {:?}, want {want:?}", p.text);
        assert_eq!(p.offset, offset, "{name}");
    }

    // Scripts which bash accepts, or whose problem it only finds when it runs the command, or which the parser cannot
    // read the way bash does
    for (name, script) in [
        ("valid script", "set -eo pipefail\nf() { echo \"$1\"; }\nf a | while read -r l; do echo \"$l\"; done\n"),
        ("double bracket", "[[ $a == b* && $x =~ ^(a|b)+$ ]] && echo ok\n"),
        ("process substitution", "diff <(sort a) <(sort b)\ntee >(cat) < /dev/null\n"),
        ("arrays", "arr=(a b)\ndeclare -A m=([k]=v)\necho \"${arr[@]}\" \"${#arr[@]}\" \"${m[k]}\"\n"),
        ("here-string", "read -r a b <<< \"x y\"\n"),
        ("case fallthrough", "case $x in\n  a) echo a ;;&\n  b) echo b ;&\n  *) : ;;\nesac\n"),
        ("function with keyword", "function f { echo a; }\nf\n"),
        ("here-document", "cat <<EOF\nit's \"$(not closed\nEOF\n"),
        ("here-document with a dash", "if true; then\n\tcat <<-EOF\n\tx\n\tEOF\nfi\n"),
        ("here-document that is not closed (a warning for bash)", "cat <<EOF\nbody\n"),
        ("error in a here-document body", "cat <<EOF\n${x<}\nEOF\n"),
        ("bad substitution", "echo ${x<}\n"),
        ("bad substitution in quotes", "echo \"${|X}/a\"\n"),
        ("bad index", "echo \"${a[0}\"\n"),
        ("bad offset", "echo ${a:(-4} x\n"),
        ("arithmetic", "echo $(( 1 + ))\n"),
        ("arithmetic with a missing operator", "echo $(( ($(date +%s)  $(date +%s)) / 86400 ))\n"),
        ("error after a backquote", "x=`date`\nif true; then\n"),
        ("error in a backquote", "x=`if true; then`\n"),
        ("error after arithmetic", "(( i++ ))\nif true; then\n"),
        ("error after a here-document", "cat <<EOF\nx\nEOF\nif true; then\n"),
        ("negation after a redirection", "[ ! -f a ] && <[ ! -f b ]\n"),
        ("operator of a test without its operand", "[[ a =~&& b ]]\n"),
        ("a function name that is not a name", "a[b]\n"),
        ("fi inside a string", "echo \"fi\"\n"),
    ] {
        assert_eq!(syntax_error(script), None, "{name}: want no error for {script:?}");
    }
}

/// The parser must not panic or hang on odd input.
#[test]
fn syntax_error_odd_input() {
    for s in [
        String::new(),
        "\x00".to_string(),
        "\u{fffd}\u{fffd}".to_string(),
        "(".repeat(5000),
        "$(".repeat(5000),
        "`".repeat(3),
        "<<".to_string(),
        "<<<".to_string(),
        "${".to_string(),
        "$((".to_string(),
    ] {
        let _ = syntax_error(&s);
    }
}

/// A command written the way Windows runners write it is the same tool: the case and the suffix do not matter.
#[test]
fn tool_spelling_on_windows() {
    for (script, tool, global, eco) in [
        ("npm install -g npm@latest", "npm", true, "npm"),
        ("npm.cmd i -g npm@11", "npm", true, "npm"),
        ("NPM install --global npm", "npm", true, "npm"),
        ("NPM.CMD ci", "npm", false, "npm"),
        ("Npm.Cmd install lodash", "npm", false, "npm"),
        ("Pip.exe install twine", "pip", false, "pypi"),
        ("PIP3.EXE install -r requirements.txt", "pip", false, "pypi"),
        ("yarn.cmd add left-pad", "yarn", false, "npm"),
        ("pnpm.CMD install", "pnpm", false, "npm"),
        ("Python.exe -m pip install requests", "pip", false, "pypi"),
    ] {
        let s = must_analyze(script);
        assert_eq!(s.commands.len(), 1, "{script:?}");
        let c = &s.commands[0];
        assert_eq!(c.tool, tool, "{script:?}");
        let inst = c.installs().unwrap_or_else(|| panic!("{script:?}: no install"));
        assert!(inst.global == global && inst.ecosystem == eco, "{script:?}: {inst:?}");
    }
}

/// TestInvariantsOnTestdata, and the seeds of FuzzAnalyze.
#[test]
fn invariants_on_testdata() {
    let dir = std::path::Path::new(env!("CARGO_MANIFEST_DIR")).join("../../internal/runscript/testdata/scripts");
    let mut scripts: Vec<String> = std::fs::read_dir(&dir)
        .unwrap()
        .map(|e| e.unwrap().path())
        .filter(|p| p.extension().is_some_and(|e| e == "sh"))
        .map(|p| std::fs::read_to_string(p).unwrap())
        .collect();
    assert!(scripts.len() >= 80);
    for seed in [
        "",
        "${{",
        "${{ }}",
        "echo ${{ x }} >> $GITHUB_ENV",
        "cat <<EOF\n${{ a }}\nEOF",
        "a | b |& c",
        "$(($(echo)))",
        "{ ; }",
        "x=(a b)\n${x[@]}",
        "\\\n",
        "'",
        "\"${{ '}}' }}\"",
        "echo é${{ 'ü' }}✓ >> $GITHUB_ENV\r\nnpm i x\r\n",
    ] {
        scripts.push(seed.to_string());
    }
    for src in &scripts {
        if let Ok(s) = analyze(src, "bash") {
            check_invariants(&s).unwrap_or_else(|e| panic!("{src:?}: {e}"));
        }
    }
}

/// Each way of nesting is limited (`syntax::MAX_NESTING`): deeper input is a parse error, not a stack overflow. The
/// test runs on a thread with the default stack of a spawned thread (2 MiB), and analyzes the deepest script the
/// parser accepts. mvdan.cc/sh has no limit (Go's stacks grow).
#[test]
fn deep_nesting_is_an_error() {
    type Shape = (&'static str, &'static str, &'static str, &'static str, &'static str, usize);
    // name, prefix, repeated part, middle, repeated end, and the fewest repetitions a script of the shape must be able
    // to have
    let shapes: &[Shape] = &[
        ("subshell", "", "( ", "a", " )", 95),
        ("command substitution", "", "$(", "a", ")", 45),
        ("block", "", "{ ", "a", "; }", 95),
        ("if", "", "if a; then ", "a", "; fi", 95),
        ("function", "", "f() { ", "a", "; }", 45),
        ("quoted substitution", "echo ", "\"$(", "x", ")\"", 30),
        ("parameter expansion", "echo ", "${a:-", "x", "}", 95),
        ("arithmetic", "echo ", "$((", "1", "))", 45),
        ("parentheses in arithmetic", "echo $((", "(", "1", ")", 95),
        ("test", "[[ ", "! ", "a", "", 95),
        ("parentheses in a test", "[[ ", "( ", "a", " )", 95),
        ("and in a test", "[[ ", "a && ", "a", "", 95),
        ("time", "", "time ", "a", "", 95),
        ("time -p", "", "time -p ", "a", "", 95),
        ("coproc", "", "coproc ", "a", "", 95),
        ("coproc of a block", "", "coproc { ", "a", "; }", 45),
        ("time in a pipeline", "a", " | time a", "", "", 85),
        ("and", "", "a && ", "a", "", 750),
        ("pipe", "", "a | ", "a", "", 750),
        ("elif", "if a; then b; ", "elif a; then b; ", "", "", 750),
        ("plus", "echo $((", "1+", "1", "", 750),
        ("power", "echo $((", "2**", "1", "", 750),
        ("assignment", "echo $((", "a=", "1", "", 750),
        ("ternary", "echo $((", "a?1:", "1", "", 750),
        ("unary", "echo $((", "- ", "1", "", 750),
    ];
    std::thread::Builder::new()
        .spawn(move || {
            let limit = syntax::MAX_NESTING * 20;
            for &(name, pre, part, mid, end, min) in shapes {
                let suf = match pre {
                    "[[ " => " ]]",
                    "echo $((" => "))",
                    "if a; then b; " => "fi",
                    _ => "",
                };
                let make = |n: usize| format!("{pre}{}{mid}{}{suf}", part.repeat(n), end.repeat(n));
                let err = syntax::parse(&make(limit)).expect_err(name);
                assert!(err.to_string().contains("nested too deeply"), "{name}: {err}");
                // bash has no limit, so it is not a syntax error for it
                assert_eq!(syntax_error(&make(limit)), None, "{name}");
                assert!(analyze(&make(limit), "").unwrap_err().is_parse_error(), "{name}");
                let (mut lo, mut hi) = (0, limit);
                while lo + 1 < hi {
                    let mid = (lo + hi) / 2;
                    if syntax::parse(&make(mid)).is_ok() { lo = mid } else { hi = mid }
                }
                assert!(lo >= min, "{name} accepts only {lo} levels");
                let s = must_analyze(&make(lo));
                check_invariants(&s).unwrap();
                let _ = s.writes_to(&["GITHUB_ENV"]);
                let _ = s.shell_pipes();
                assert_eq!(syntax_error(&make(lo)), None, "{name}");
            }
        })
        .unwrap()
        .join()
        .unwrap();
}

/// A link of a left-associative chain (`&&`, `||`, `|`, the operators of arithmetic) wraps the tree read before it,
/// so chains around chains nest as deep as all of them together, though the parser never reads deeper than one of
/// them. Such a tree is limited too: wrapping 50 links in a block 40 times was a stack overflow when the analysis
/// walked the tree. The test runs on a thread with the default stack of a spawned thread (2 MiB).
#[test]
fn deep_trees_of_chains_are_an_error() {
    type Shape = (&'static str, fn(usize) -> String, usize);
    fn wrapped(n: usize, step: impl Fn(&str) -> String) -> String {
        (0..n).fold("a".to_string(), |s, _| step(&s))
    }
    // name, the script with n steps, and the fewest steps a script of the shape must be able to have
    let shapes: &[Shape] = &[
        ("and in blocks", |n| wrapped(n, |s| format!("{{ {s}; }}{}", " && a".repeat(50))), 12),
        ("pipes in subshells", |n| wrapped(n, |s| format!("( {s} ){}", " | a".repeat(50))), 12),
        ("pipes in and", |n| wrapped(n, |s| format!("{{ {s}; }}{}{}", " | a".repeat(25), " || a".repeat(25))), 12),
        ("and in substitutions", |n| wrapped(n, |s| format!("echo $({s}){}", " && a".repeat(50))), 10),
        ("pipes in time", |n| wrapped(n, |s| format!("time {s}{}", " | a".repeat(50))), 12),
        (
            "arithmetic in parentheses",
            |n| format!("echo $(({}))", wrapped(n, |s| format!("({s}){}", "+1".repeat(50)))),
            12,
        ),
        (
            "operators of arithmetic",
            |n| {
                let ops = ["*", "+", "<<", "<", "==", "&", "^", "|", "&&", "||", ","];
                let expr: String = ops.iter().map(|op| format!("{op}1").repeat(n)).collect();
                format!("echo $((1{expr}))")
            },
            65,
        ),
    ];
    std::thread::Builder::new()
        .spawn(move || {
            for &(name, make, min) in shapes {
                let limit = 200;
                let err = syntax::parse(&make(limit)).expect_err(name);
                assert!(err.to_string().contains("nested too deeply"), "{name}: {err}");
                let (mut lo, mut hi) = (0, limit);
                while lo + 1 < hi {
                    let mid = (lo + hi) / 2;
                    if syntax::parse(&make(mid)).is_ok() { lo = mid } else { hi = mid }
                }
                assert!(lo >= min, "{name} accepts only {lo} steps");
                let f = syntax::parse(&make(lo)).unwrap();
                let mut nodes = 0;
                syntax::walk(syntax::Node::File(&f), &mut |_| {
                    nodes += 1;
                    true
                });
                assert!(nodes > 0);
                let s = must_analyze(&make(lo));
                check_invariants(&s).unwrap();
                let _ = s.writes_to(&["GITHUB_ENV"]);
                let _ = s.shell_pipes();
                assert_eq!(syntax_error(&make(lo)), None, "{name}");
            }
        })
        .unwrap()
        .join()
        .unwrap();
}
