//! The port of macos_script_aware.go: whether a step is written for more than one system, decided from the parsed
//! script (and the parsed expressions of the step), so that macos-gnu-flags leaves it alone. Nothing here looks at the
//! text of the script with a regular expression: it reads the command words, the arguments of a command, the
//! parameters that are expanded and the words that a test or a case compares.

use std::collections::{HashMap, HashSet};
use std::sync::{Arc, LazyLock};

use jactionlint_shell::runscript::{Command, Script, Word};
use jactionlint_shell::syntax::{self, CallExpr, Node, WordPart};
use jactionlint_workflow::ast::Str;

use crate::support::exprs::cond_expr;
use crate::support::helpers::{refs_read, sanitize_expressions_in_script};
use crate::support::refs::{ExprRef, collect_expr_refs, string_expr_refs};

/// `gnuPrefixedCommands`: the names that Homebrew gives to the GNU tools when it installs them next to the BSD ones.
static GNU_PREFIXED_COMMANDS: &[&str] = &[
    "gsed",
    "gdate",
    "gstat",
    "gtar",
    "ggrep",
    "gawk",
    "gcp",
    "gmv",
    "gls",
    "greadlink",
    "gxargs",
    "gfind",
    "gtee",
    "gsort",
    "ghead",
    "gtail",
    "gwc",
    "gcut",
    "gtr",
    "gmktemp",
    "gbase64",
    "gtimeout",
    "gdu",
    "ginstall",
];

/// `wrapperSpec`: a command that runs the command after it: the options of the wrapper which take a value (the option
/// and its value are skipped) and the number of positional words that come before the command (`timeout 5 cmd`).
struct WrapperSpec {
    with_value: HashSet<&'static str>,
    positional: usize,
}

fn spec(with_value: &[&'static str], positional: usize) -> WrapperSpec {
    WrapperSpec { with_value: with_value.iter().copied().collect(), positional }
}

/// `wrapperCommands`: the commands that run the command that follows them, with the options that take a value.
static WRAPPER_COMMANDS: LazyLock<HashMap<&'static str, WrapperSpec>> = LazyLock::new(|| {
    HashMap::from([
        // Taken from the --help of each tool: the options with an argument in a separate word, short and long
        (
            "sudo",
            spec(
                &[
                    "-C",
                    "--close-from",
                    "-D",
                    "--chdir",
                    "-g",
                    "--group",
                    "-h",
                    "--host",
                    "-p",
                    "--prompt",
                    "-R",
                    "--chroot",
                    "-r",
                    "--role",
                    "-t",
                    "--type",
                    "-T",
                    "--command-timeout",
                    "-U",
                    "--other-user",
                    "-u",
                    "--user",
                ],
                0,
            ),
        ),
        ("doas", spec(&["-u", "-C"], 0)),
        // -S and --split-string are read by env_split_string
        ("env", spec(&["-u", "--unset", "-C", "--chdir"], 0)),
        ("command", spec(&[], 0)),
        ("exec", spec(&["-a"], 0)),
        ("time", spec(&["-f", "--format", "-o", "--output"], 0)),
        ("nohup", spec(&[], 0)),
        ("nice", spec(&["-n", "--adjustment"], 0)),
        ("timeout", spec(&["-k", "--kill-after", "-s", "--signal"], 1)),
        ("stdbuf", spec(&["-i", "--input", "-o", "--output", "-e", "--error"], 0)),
        ("ionice", spec(&["-c", "--class", "-n", "--classdata", "-p", "--pid", "-P", "--pgid", "-u", "--uid"], 0)),
        ("setsid", spec(&[], 0)),
        ("chronic", spec(&[], 0)),
        (
            "xargs",
            spec(
                &[
                    "-a",
                    "--arg-file",
                    "-d",
                    "--delimiter",
                    "-E",
                    "-I",
                    "-L",
                    "--max-lines",
                    "-n",
                    "--max-args",
                    "-P",
                    "--max-procs",
                    "-s",
                    "--max-chars",
                    "--process-slot-var",
                    "-J",
                    "-R",
                    "-S",
                ],
                0,
            ),
        ),
    ])
});

/// `path.Base` of Go.
pub(crate) fn path_base(p: &str) -> &str {
    if p.is_empty() {
        return ".";
    }
    let t = p.trim_end_matches('/');
    if t.is_empty() {
        return "/";
    }
    match t.rfind('/') {
        Some(i) => &t[i + 1..],
        None => t,
    }
}

/// `isAssignmentWord`: the word is a variable assignment (`VAR=value`), as `env VAR=value cmd` has.
fn is_assignment_word(w: &str) -> bool {
    let Some((name, _)) = w.split_once('=') else { return false };
    if name.is_empty() {
        return false;
    }
    name.char_indices()
        .all(|(i, c)| c == '_' || c.is_ascii_lowercase() || c.is_ascii_uppercase() || (i > 0 && c.is_ascii_digit()))
}

/// `cmdWord`: a word of a simple command: its literal text ("" for a word that is not literal) and, when it comes
/// from a script that runscript read, that word.
#[derive(Clone)]
struct CmdWord {
    text: String,
    src: Option<Arc<Word>>,
}

/// `commandWordOf`: the words of a simple command and the index of the real command in them, after the wrappers,
/// their options with the values of these, and the assignments; `None` when it is not a literal word. The words are
/// the ones given, except that the value of `env -S` (which is a command line) is split into words and put in place
/// of the option.
fn command_word_of(mut words: Vec<CmdWord>) -> (Vec<CmdWord>, Option<usize>) {
    let mut i = 0;
    while i < words.len() {
        let w = words[i].text.clone();
        if w.is_empty() {
            return (words, None);
        }
        if is_assignment_word(&w) {
            i += 1;
            continue;
        }
        let base = path_base(&w);
        let Some(spec) = WRAPPER_COMMANDS.get(base) else { return (words, Some(i)) };
        let is_env = base == "env";
        i += 1;
        while i < words.len() {
            let o = words[i].text.clone();
            if o.is_empty() {
                return (words, None);
            }
            if o == "--" {
                i += 1;
                break;
            }
            if o.len() > 1 && o.starts_with('-') {
                if is_env {
                    // env -S and --split-string: the value is a command line, which runs
                    if let Some((value, used)) = env_split_string(&words, i) {
                        if value.is_empty() && used > 1 {
                            return (words, None); // the value is not a literal word
                        }
                        // The words of the operand have no place of their own in the script (and are split on
                        // white space, without the quoting of a shell): src is None, so only the check of what a
                        // script is written for uses them, and a command in an operand of env -S is not reported.
                        let mut expanded: Vec<CmdWord> = words[..i].to_vec();
                        expanded.extend(value.split_whitespace().map(|f| CmdWord { text: f.to_string(), src: None }));
                        expanded.extend_from_slice(&words[i + used..]);
                        words = expanded;
                        continue;
                    }
                }
                i += 1 + option_value_words(spec, &o);
                continue;
            }
            if is_assignment_word(&o) {
                i += 1;
                continue;
            }
            break;
        }
        i += spec.positional;
    }
    (words, None)
}

/// `realCommand`: the command that a simple command of a script really runs. runscript has found it for the wrappers
/// that it knows (sudo, env, nice, timeout, ...) and that is trusted, unless [`command_word_of`] finds a command
/// further on in the same words (`xargs`, `ionice`, `setsid`, `chronic`, or a cluster such as `sudo -Eu root`). A
/// command in the operand of `env -S` is not found: its words have no place in the script.
pub(crate) fn real_command(c: &Command) -> Command {
    let Some(name_word) = &c.name_word else { return c.clone() };
    let words: Vec<CmdWord> = c
        .words
        .iter()
        .map(|w| CmdWord { text: if w.dynamic() { String::new() } else { w.value.clone() }, src: Some(w.clone()) })
        .collect();
    let (words, i) = command_word_of(words);
    let Some(i) = i.filter(|&i| i < words.len()) else { return c.clone() };
    // runscript knows wrappers that command_word_of does not (so command_word_of can stop earlier, at one of them),
    // and command_word_of knows options that runscript does not (so it can go further). Only a command that is after
    // the one of runscript is taken, and the words of an operand of env -S, which have no place in the script, never
    // are.
    let name = path_base(&words[i].text);
    match &words[i].src {
        Some(src) if src.loc.offset > name_word.loc.offset && name != c.name => {}
        _ => return c.clone(),
    }
    let mut args = Vec::new();
    for w in &words[i + 1..] {
        let Some(src) = &w.src else { return c.clone() };
        args.push(src.clone());
    }
    let mut nc = c.clone();
    nc.name = name.to_string();
    nc.args = args;
    nc
}

/// `realCommands`: the commands of the script as they are really run (see [`real_command`]).
pub(crate) fn real_commands(s: &Script) -> Vec<Command> {
    s.commands.iter().map(real_command).collect()
}

/// `optionValueWords`: how many of the words after the option the option takes as its value: 1 for an option that
/// takes a value, or a cluster of short options whose last letter takes one (`-Eu user`), and 0 when the value is in
/// the word (`-uuser`, `--user=x`) or the option has none.
fn option_value_words(spec: &WrapperSpec, o: &str) -> usize {
    if spec.with_value.contains(o) {
        return 1;
    }
    let b = o.as_bytes();
    if b.len() > 2 && b[1] != b'-' {
        for (k, c) in o[1..].char_indices() {
            if spec.with_value.contains(format!("-{c}").as_str()) {
                if k == o.len() - 2 {
                    return 1; // the last letter takes the next word
                }
                return 0; // the rest of the word is its value
            }
        }
    }
    0
}

/// `envSplitString`: reads `-S value`, `-Svalue`, `--split-string value` and `--split-string=value` of env at
/// `words[i]`. It returns the value and the number of words that the option and its value take, or `None` when it is
/// not such an option.
fn env_split_string(words: &[CmdWord], i: usize) -> Option<(String, usize)> {
    let o = &words[i].text;
    if o == "-S" || o == "--split-string" {
        if i + 1 >= words.len() {
            return Some((String::new(), 1));
        }
        return Some((words[i + 1].text.clone(), 2));
    }
    if let Some(v) = o.strip_prefix("--split-string=") {
        return Some((v.to_string(), 1));
    }
    let b = o.as_bytes();
    if o.starts_with("-S") && b.len() > 2 && b[1] != b'-' {
        return Some((o[2..].to_string(), 1));
    }
    None
}

/// `stepConditionReadsTheSystem`: the `if:` of a step reads the context runner or matrix, which can keep the step
/// from running on macOS.
pub(crate) fn step_condition_reads_the_system(cond: Option<&Str>) -> bool {
    let Some(cond) = cond else { return false };
    let mut refs: Vec<ExprRef> = Vec::new();
    if cond.value.contains("${{") {
        refs = string_expr_refs(&cond.value).0;
    } else if let Ok(n) = cond_expr(cond) {
        collect_expr_refs(&n, None, &mut refs);
    }
    refs_read(&refs, &["runner"]) || refs_read(&refs, &["matrix"])
}

/// `scriptIsForMoreSystems`: the script is written for more than one system, or for the GNU tools:
///
/// - it reads `runner.os` or `matrix.os` in an expression, or expands `$OSTYPE` or `$RUNNER_OS`;
/// - it calls `uname` or `sw_vers` (the words of a test or a case are compared with what they print);
/// - one of its command words is a GNU tool by its Homebrew name (`gsed`, `gdate`, ...), or it names a `gnubin`
///   directory (which Homebrew puts the GNU tools under with their plain names). `brew install coreutils` alone is not
///   enough: the formula is keg-only, so the BSD tool stays first on the PATH;
/// - it asks a tool for its version and looks for the word GNU in it with grep (`sed --version | grep GNU`).
///
/// A script that cannot be parsed counts as written for more systems: nothing is known about it.
pub(crate) fn script_is_for_more_systems(script: &str) -> bool {
    let refs = string_expr_refs(script).0;
    if refs_read(&refs, &["runner", "os"]) || refs_read(&refs, &["matrix", "os"]) {
        return true;
    }
    let Ok(f) = syntax::parse(&sanitize_expressions_in_script(script)) else { return true };
    let (mut found, mut looks_for_gnu, mut asks_version) = (false, false, false);
    syntax::walk(Node::File(&f), &mut |node| {
        if found {
            return false;
        }
        match node {
            Some(Node::CallExpr(n)) => {
                found = call_is_for_more_systems(n);
                looks_for_gnu = looks_for_gnu || call_looks_for_gnu(n);
            }
            Some(Node::ParamExp(n)) => {
                if n.param.as_ref().is_some_and(|p| p.value == "OSTYPE" || p.value == "RUNNER_OS") {
                    found = true;
                }
            }
            Some(Node::Lit(n)) => {
                found = n.value.contains("gnubin");
                asks_version = asks_version || n.value == "--version";
            }
            Some(Node::SglQuoted(n)) => found = n.value.contains("gnubin"),
            _ => {}
        }
        !found
    });
    // The word GNU is a marker only where a script looks for it in the output of a tool that is asked for its
    // version: `sed --version | grep GNU`. A word GNU anywhere else (`echo GNU`) is only a word.
    found || (looks_for_gnu && asks_version)
}

fn literal_words(c: &CallExpr) -> Vec<CmdWord> {
    c.args.iter().map(|a| CmdWord { text: literal_word(a), src: None }).collect()
}

/// `callLooksForGNU`: the command is grep (or egrep, fgrep, rg) with the word GNU as an argument.
fn call_looks_for_gnu(c: &CallExpr) -> bool {
    let (words, i) = command_word_of(literal_words(c));
    let Some(i) = i.filter(|&i| i < words.len()) else { return false };
    if !matches!(path_base(&words[i].text), "grep" | "egrep" | "fgrep" | "rg") {
        return false;
    }
    words[i + 1..].iter().any(|w| w.text == "GNU")
}

/// `callIsForMoreSystems`: looks at the command word of a simple command, after the wrappers.
fn call_is_for_more_systems(c: &CallExpr) -> bool {
    let (words, i) = command_word_of(literal_words(c));
    let Some(i) = i.filter(|&i| i < words.len()) else { return false };
    let name = path_base(&words[i].text);
    name == "uname" || name == "sw_vers" || GNU_PREFIXED_COMMANDS.contains(&name)
}

/// `literalWord`: the text of a word that has no expansion, with the quotes removed, and "" for any other word.
fn literal_word(w: &syntax::Word) -> String {
    let mut b = String::new();
    for p in &w.parts {
        match p {
            WordPart::Lit(l) => b.push_str(&l.value),
            WordPart::SglQuoted(q) => b.push_str(&q.value),
            WordPart::DblQuoted(d) => {
                for q in &d.parts {
                    let WordPart::Lit(l) = q else { return String::new() };
                    b.push_str(&l.value);
                }
            }
            _ => return String::new(),
        }
    }
    b
}

#[cfg(test)]
mod tests {
    use super::*;
    use jactionlint_shell::runscript;
    use jactionlint_workflow::ast::Pos;

    #[test]
    fn real_command_trusts_runscript_where_it_is_further() {
        for (script, want) in [
            ("xvfb-run sed -i s/a/b/ f", "sed"), // runscript knows xvfb-run, command_word_of does not
            ("xvfb-run -a sed -i s/a/b/ f", "sed"),
            ("sudo -Eu root cp --parents a b", "cp"), // command_word_of reads the cluster, runscript took root
            ("xargs -n 1 grep -P x", "grep"),
            ("env -S 'sed -i x f'", ""),
        ] {
            let s = runscript::analyze(script, "bash").unwrap();
            let mut got = "";
            let cmds = real_commands(&s);
            for c in &cmds {
                if c.name == "sed" || c.name == "cp" || c.name == "grep" {
                    got = c.name.as_str();
                }
            }
            assert_eq!(got, want, "{script:?}");
        }
    }

    #[test]
    fn script_is_for_more_systems_cases() {
        for (script, want) in [
            // A script that tests the system
            (r#"if [ "$(uname -s)" = Darwin ]; then echo a; fi"#, true),
            (r#"[[ "$OSTYPE" == darwin* ]] && echo a"#, true),
            (r#"echo "${RUNNER_OS}""#, true),
            ("echo ${{ runner.os }}", true),
            ("echo ${{ matrix.os }}", true),
            ("sw_vers -productVersion", true),
            // A script that uses the GNU tools: the command word, the arguments of brew, the directory of the names
            ("gsed -i 's/a/b/' f", true),
            ("gdate -d yesterday", true),
            ("gcp --parents a b", true),
            ("sudo gsed -i x f", true),
            ("env LC_ALL=C gsed -i x f", true),
            (r#"PATH="$(brew --prefix)/opt/gnu-sed/libexec/gnubin:$PATH""#, true),
            ("brew install coreutils", false), // keg-only: the BSD tool stays first on the PATH
            ("brew install --quiet gnu-tar grep", false),
            ("brew install jq && brew install grep", false),
            ("sed --version | grep GNU", true),
            // The options of a wrapper and their values are not the command
            ("sudo -u deploy gsed -i x f", true),
            ("sudo -E -u deploy -g ci uname", true),
            ("env -u FOO gsed -i x f", true),
            ("env -i FOO=1 gdate -d x", true),
            ("timeout 5 uname -s", true),
            ("timeout -k 1 5 gsed -i x f", true),
            ("nice -n 10 gsed -i x f", true),
            ("stdbuf -oL gsed -i x f", true),
            ("ionice -c 2 -n 7 gsed -i x f", true),
            ("xargs -n 1 gsed -i x", true),
            ("sudo -u gsed sed -i x f", false),
            ("env -u uname sed -i x f", false),
            ("sudo -u deploy sed -i x f", false),
            ("timeout 5 sed -i x f", false),
            // A cluster whose last letter takes a value: the next word is the value
            ("sudo -Eu user gsed -i x f", true),
            ("sudo -En gsed -i x f", true),
            ("sudo -Eu gsed sed -i x f", false),
            ("sudo -Eu user sed -i x f", false),
            ("sudo -uuser gsed -i x f", true),
            ("sudo -Euuser gsed -i x f", true),
            // env -S is a command line
            ("env -S 'gsed -i x f'", true),
            ("env -S gsed -i x f", true),
            ("env --split-string 'gsed -i x f'", true),
            ("env --split-string=gsed", true),
            ("env -S'gsed -i x f'", true),
            ("env -S 'FOO=1 gsed -i x'", true),
            ("env -S 'sudo -u deploy gsed -i x'", true),
            ("env -S 'sed -i x f'", false),
            (r#"env -S "sed -i $X""#, false),
            // The word GNU is a marker only where a version is searched for it
            ("sed --version 2>&1 | grep -q GNU", true),
            ("echo GNU; grep -P x f", false),
            ("grep GNU notes.txt", false),
            ("echo GNU; sed --version | head -1", false),
            // The long options with an argument in a separate word, and with the argument glued
            ("xargs --max-args 1 gsed -i x f", true),
            ("xargs --max-args=1 gsed -i x f", true),
            ("ionice --class 2 gsed -i x f", true),
            ("ionice --class 2 --classdata 7 gsed x", true),
            ("sudo --user deploy gsed -i x f", true),
            ("sudo --user=deploy gsed -i x f", true),
            ("sudo --chdir /tmp --group ci gsed x", true),
            ("env --unset FOO gsed -i x f", true),
            ("env --chdir /tmp gsed -i x f", true),
            ("timeout --signal KILL --kill-after 1 5 gsed x", true),
            ("nice --adjustment 5 gsed -i x f", true),
            ("stdbuf --output L --error 0 gsed x", true),
            ("xargs --max-args 1 sed -i x f", false),
            ("ionice --class 2 sed -i x f", false),
            ("sudo --user gsed sed -i x f", false),
            // A script that cannot be read is not known
            (r#"if [ -z "$X" ]; then"#, true),
            // Words that only look like them
            ("gcloud auth login; echo $GCP_PROJECT", false),
            ("echo GCP", false),
            ("export GCPKEY=1", false),
            ("ggcp --parents a b", false),
            (r#"echo "$GITHUB_ACTOR is the username""#, false),
            (r#"echo "${MY_OSTYPE_FILE:-none}""#, false),
            ("brew install jq", false),
            ("brew install jq && grep -P x f", false),
            ("brew install jq; grep -P x f", false),
            ("gsutil cp a gs://b", false),
            ("ls docs/gnu_format.md", false),
            ("sed -i 's/a/b/' f", false),
            ("echo macos Darwin", false),
            (r#"echo "gsed is a command""#, false),
            ("# gsed -i x f", false),
            ("grep -P x f # uname", false),
            ("echo ${{ github.event_name }} && grep -P x f", false),
        ] {
            assert_eq!(script_is_for_more_systems(script), want, "{script:?}");
        }
    }

    #[test]
    fn step_condition_reads_the_system_cases() {
        for (cond, want) in [
            ("runner.os == 'Linux'", true),
            ("${{ runner.os != 'macOS' }}", true),
            ("matrix.os == 'ubuntu-latest'", true),
            ("contains(matrix['os'], 'ubuntu')", true),
            ("github.event_name == 'push'", false),
            ("always()", false),
            ("steps.a.outputs.x == 'runner.os'", false),
            ("${{ github.ref_name == 'matrix.x' }}", false),
        ] {
            let s = Str { value: cond.to_string(), pos: Pos::new(1, 1), ..Default::default() };
            assert_eq!(step_condition_reads_the_system(Some(&s)), want, "{cond:?}");
        }
    }
}
