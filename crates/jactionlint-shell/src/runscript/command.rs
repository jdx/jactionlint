//! command.go: the simple commands of the script, their names, wrappers, tools and options.

use std::collections::{HashMap, HashSet};
use std::sync::{Arc, LazyLock};

use jactionlint_core::gofmt::go_to_lower;
use regex::Regex;

use super::install::Install;
use super::publish::{Publish, publish_of};
use super::tools::tool_value_flags;
use super::{Loc, Word};

/// A simple command: `name args...` with its assignments and redirections.
#[derive(Clone, Debug, Default)]
pub struct Command {
    /// The index of the command in [`Script::commands`](super::Script::commands).
    pub index: usize,
    pub loc: Loc,
    /// All words of the command as written, wrappers included.
    pub words: Vec<Arc<Word>>,
    /// The commands in front of the real one: `sudo -E env A=1 pip install x` has [sudo env]. Understood: sudo,
    /// doas, env, command, exec, builtin, time, nohup, nice, timeout, stdbuf, xvfb-run.
    pub wrappers: Vec<String>,
    /// The base name of the real command (`/usr/bin/pip3` is `pip3`), "" if it is not static. For a dynamic name,
    /// see `name_word`.
    pub name: String,
    /// The word of the command name, None if the command has no name (only `export`-like forms). It is one of
    /// `words`.
    pub name_word: Option<Arc<Word>>,
    /// The canonical name of the tool, if it is one of the tools the analyzer knows: pip (also pip3, pip3.11,
    /// python -m pip), npm, pnpm, yarn, bun, aube, aubx, npx, cargo, go, gem, apt (also apt-get), brew, uv, pipx,
    /// twine, gh, curl, wget, tee, and the shells (sh, bash, zsh, ...). Otherwise "".
    pub tool: String,
    /// The words after the tool. For `python -m pip install x` they start after `pip`, so `args[0]` is `install`
    /// there like for `pip install x`.
    pub args: Vec<Arc<Word>>,
    /// The options in `args`, in order, with their values.
    pub flags: Vec<Flag>,
    /// The words of `args` which are not flags or flag values.
    pub positional: Vec<Arc<Word>>,
    /// The variable assignments in front of the command (`A=1 B=2 cmd`): indexes of
    /// [`Script::assignments`](super::Script::assignments).
    pub assigns: Vec<usize>,
    /// The redirections attached to this command, including heredocs: indexes of
    /// [`Script::redirects`](super::Script::redirects).
    pub redirects: Vec<usize>,
    /// The pipeline the command is a stage of (an index of [`Script::pipelines`](super::Script::pipelines)), None if
    /// it is not in one. `stage` is the index of the stage.
    pub pipeline: Option<usize>,
    pub stage: usize,
    /// Whether the script handles the exit status of the command, so a failure does not stop it under `set -e`: the
    /// command is in the condition of `if`, `elif`, `while` or `until`, is negated with `!`, or is the operand of
    /// `&&` or `||` that is not the last one (`cmd || true`). It is also set for the commands of a `{ }` group or
    /// `( )` subshell in such a place.
    pub tested: bool,
    /// Whether `tested` is only because the command is the left operand of `&&`. Its failure is then the status of
    /// the list, which a group or a subshell passes on. It is cleared for a command in a pipeline stage when a later
    /// statement of the same group overwrites that status.
    pub and_only: bool,
    /// Whether the command is in the condition of `while` or `until`.
    pub loop_cond: bool,
    /// Whether the command is in the body of a `for`, `while`, `until` or `select` loop. A command there runs for
    /// each round, so what it does with its input does not end the stream of the stage the loop is in.
    pub loop_body: bool,
    /// Whether the command is in the body of a function. The body runs when the function is called, not where it is
    /// defined, so the assignments of the whole script (and the prefix assignments of the call) can come before it.
    pub in_func: bool,
    /// Whether the command may not run, or runs in another shell than the one that holds the variables of the
    /// script: it is in a branch of `if` or `case`, a loop, the right operand of `&&` or `||`, a function, a
    /// subshell, a substitution, a pipeline or a background job.
    pub cond: bool,
    /// The end offset of the innermost of the constructs that make the command `cond` (the branch, loop body, operand
    /// and so on it is in): a command after it no longer shares its fate. 0 when the command is not `cond`. Not in
    /// v2.
    pub cond_end: usize,
    /// True for declaration builtins: export, declare, local, readonly, typeset. Their assignments are in `assigns`.
    pub decl: bool,

    pub(super) install: Option<Box<Install>>,
}

/// An option of a command.
#[derive(Clone, Debug)]
pub struct Flag {
    pub word: Arc<Word>,
    /// The option without a value: `--version` for `--version=1.2`, `-r` for `-rreq.txt` and `-r req.txt`. Short
    /// options which are clustered (`-yq`) are one flag named `-yq`, see [`Command::has_flag`].
    pub name: String,
    /// The value, None if the option has none. It is a separate word for `--version 1.2`.
    pub value: Option<Arc<Word>>,
}

/// A variable assignment.
#[derive(Clone, Debug, Default)]
pub struct Assignment {
    pub loc: Loc,
    pub name: String,
    /// None for `A=` or `declare A`.
    pub value: Option<Word>,
    /// `+=`
    pub append: bool,
    /// `A=(...)`
    pub array: bool,
    /// Whether the assignment may not happen, or happens in another shell, see [`Command::cond`].
    pub cond: bool,
    /// The command the assignment is a prefix of or the declaration builtin it belongs to (an index of
    /// [`Script::commands`](super::Script::commands)), None for a plain `A=1` statement.
    pub cmd: Option<usize>,
}

/// Whether a flag named `f` is the single letter option `n` (`-y`) in a cluster (`-yq`).
fn in_cluster(f: &str, n: &str) -> bool {
    let (f, n) = (f.as_bytes(), n.as_bytes());
    n.len() == 2 && n[0] == b'-' && n[1] != b'-' && f.len() > 2 && f[0] == b'-' && f[1] != b'-'
}

impl Command {
    /// A command that another program starts with these words, not the script: the program of `find -exec`. Its
    /// name, wrappers, tool, arguments and installation are resolved as for a command of the script; the fields that
    /// describe its place in the script keep their defaults. Not in v2.
    pub fn from_words(words: Vec<Arc<Word>>, loc: Loc) -> Command {
        let mut c = Command { loc, words, ..Default::default() };
        resolve(&mut c);
        c.install = super::install::install_of(&c).map(Box::new);
        c
    }

    /// HasFlag: whether the command has any of the flags, given with their dashes (`-y`, `--yes`). Single letter
    /// options are also found in clusters (`-yq` has `-y`).
    pub fn has_flag(&self, names: &[&str]) -> bool {
        self.flag(names).is_some()
    }

    /// Flag: the first flag with one of the names, None if there is none.
    pub fn flag(&self, names: &[&str]) -> Option<&Flag> {
        self.flags.iter().find(|f| {
            names
                .iter()
                .any(|n| f.name == *n || (in_cluster(&f.name, n) && f.name.as_bytes()[1..].contains(&n.as_bytes()[1])))
        })
    }

    /// FlagValues: the values of all flags with one of the names.
    pub fn flag_values(&self, names: &[&str]) -> Vec<Arc<Word>> {
        let mut out = Vec::new();
        for f in &self.flags {
            for n in names {
                let Some(v) = &f.value else {
                    continue;
                };
                // A cluster ending in a flag which takes a value (-qr req.txt) has the value of that last flag.
                if f.name == *n || (in_cluster(&f.name, n) && f.name.as_bytes().last() == Some(&n.as_bytes()[1])) {
                    out.push(v.clone());
                }
            }
        }
        out
    }

    /// Verb: the first positional argument (`install` of `pip install x`), "" if there is none or it is dynamic.
    pub fn verb(&self) -> &str {
        self.sub(0)
    }

    /// Sub: the i-th positional argument, "" if there is none or it contains an expression or expansion.
    pub fn sub(&self, i: usize) -> &str {
        match self.positional.get(i) {
            Some(w) if !w.dynamic() => &w.value,
            _ => "",
        }
    }

    /// Installs: the command as a package installation, None if it is not one. See [`Install`].
    pub fn installs(&self) -> Option<&Install> {
        self.install.as_deref()
    }

    /// Publishes: the command as a publish of a package or release, None if it is not one.
    pub fn publishes(&self) -> Option<Publish> {
        publish_of(self)
    }

    /// Whether the name word of the command is this word.
    pub fn is_name_word(&self, w: &Arc<Word>) -> bool {
        self.name_word.as_ref().is_some_and(|n| Arc::ptr_eq(n, w))
    }
}

pub(super) fn set(s: &'static str) -> HashSet<&'static str> {
    s.split_whitespace().collect()
}

/// wrapper commands: name -> options which take a value
static WRAPPERS: LazyLock<HashMap<&'static str, HashSet<&'static str>>> = LazyLock::new(|| {
    HashMap::from([
        (
            "sudo",
            set(
                "-u -g -h -p -C -D -R -T -U -r -t --user --group --host --prompt --close-from --chdir --chroot --role --type",
            ),
        ),
        ("doas", set("-u -C")),
        ("env", set("-u -C -S --unset --chdir --split-string")),
        ("command", HashSet::new()),
        ("exec", set("-a")),
        ("builtin", HashSet::new()),
        ("time", set("-f -o --format --output")),
        ("nohup", HashSet::new()),
        ("nice", set("-n --adjustment")),
        ("timeout", set("-s -k --signal --kill-after")),
        ("stdbuf", set("-i -o -e --input --output --error")),
        ("xvfb-run", set("-e -f -n -p -s --error-file --auth-file --server-num --server-args")),
    ])
});

/// reAssignWord: `^[A-Za-z_][A-Za-z0-9_]*=`
fn is_assign_word(v: &str) -> bool {
    let b = v.as_bytes();
    if b.is_empty() || !(b[0].is_ascii_alphabetic() || b[0] == b'_') {
        return false;
    }
    let mut i = 1;
    while i < b.len() && (b[i].is_ascii_alphanumeric() || b[i] == b'_') {
        i += 1;
    }
    i < b.len() && b[i] == b'='
}

/// `path.Base` of Go.
pub(super) fn path_base(p: &str) -> String {
    if p.is_empty() {
        return ".".to_string();
    }
    let p = p.trim_end_matches('/');
    if p.is_empty() {
        return "/".to_string();
    }
    match p.rfind('/') {
        Some(i) => p[i + 1..].to_string(),
        None => p.to_string(),
    }
}

/// resolve finds the real command behind the wrappers and splits its arguments.
pub(super) fn resolve(c: &mut Command) {
    let mut i = 0;
    while i < c.words.len() {
        let w = &c.words[i];
        if w.dynamic() {
            break;
        }
        let base = path_base(&w.value);
        let Some(opts) = WRAPPERS.get(base.as_str()) else {
            break;
        };
        c.wrappers.push(base.clone());
        i += 1;
        while i < c.words.len() {
            let a = &c.words[i];
            let v = a.value.as_str();
            if base == "env" && is_assign_word(v) {
                i += 1;
                continue;
            }
            if base == "timeout" && !v.starts_with('-') {
                // the duration
                i += 1;
                break;
            }
            if base == "command" && (v == "-v" || v == "-V") {
                // a query, nothing is run
                let n = c.words.len();
                finish(c, n);
                return;
            }
            if !v.starts_with('-') || a.dynamic() || v == "-" || v == "--" {
                if v == "--" {
                    i += 1;
                }
                break;
            }
            i += 1;
            if opts.contains(v) && i < c.words.len() {
                i += 1;
            }
        }
    }
    finish(c, i);
}

fn finish(c: &mut Command, i: usize) {
    if i >= c.words.len() {
        return;
    }
    let name_word = c.words[i].clone();
    if !name_word.dynamic() {
        c.name = path_base(&name_word.value);
    }
    c.name_word = Some(name_word);
    let (tool, args) = canonical_tool(&c.name, &c.words[i + 1..]);
    c.tool = tool;
    c.args = args;
    split_args(c);
}

static RE_PIP: LazyLock<Regex> = LazyLock::new(|| Regex::new(r"^pip[0-9.]*$").unwrap());
pub(super) static RE_PYTHON: LazyLock<Regex> = LazyLock::new(|| Regex::new(r"^(python|py)[0-9.]*$").unwrap());

pub(super) static SHELLS: LazyLock<HashSet<&'static str>> =
    LazyLock::new(|| set("sh bash zsh dash ash ksh fish busybox toybox"));

/// canonicalTool maps the command name (and for python -m the module) to a tool name and returns the arguments
/// after the tool.
fn canonical_tool(name: &str, args: &[Arc<Word>]) -> (String, Vec<Arc<Word>>) {
    // the spelling on Windows: `NPM.CMD`, `Pip.exe`, `python.EXE`; the name of a tool is compared in lower case
    // without the suffix
    let mut name = go_to_lower(name);
    for suffix in [".exe", ".cmd", ".bat"] {
        if let Some(n) = name.strip_suffix(suffix) {
            name = n.to_string();
        }
    }
    if name.is_empty() {
        return (String::new(), args.to_vec());
    }
    if RE_PIP.is_match(&name) {
        return ("pip".to_string(), args.to_vec());
    }
    if RE_PYTHON.is_match(&name) {
        // python [interpreter options] -m MODULE
        if let Some((m, rest)) = python_module(&name, args)
            && matches!(m.as_str(), "pip" | "pipx" | "twine" | "uv")
        {
            return (m, rest.to_vec());
        }
        return (String::new(), args.to_vec());
    }
    if name == "apt-get" || name == "aptitude" {
        return ("apt".to_string(), args.to_vec());
    }
    if name == "cargo-binstall" {
        let mut out =
            vec![Arc::new(Word { raw: "binstall".to_string(), value: "binstall".to_string(), ..Default::default() })];
        out.extend(args.iter().cloned());
        return ("cargo".to_string(), out);
    }
    if name == "pnpx" {
        return ("pnpm-dlx".to_string(), args.to_vec());
    }
    match name.as_str() {
        "pip" | "npm" | "pnpm" | "yarn" | "bun" | "aube" | "aubx" | "npx" | "bunx" | "cargo" | "go" | "gem" | "apt"
        | "brew" | "uv" | "uvx" | "pipx" | "twine" | "gh" | "curl" | "wget" | "tee" | "poetry" | "flit" | "hatch"
        | "eval" | "source" | "." => return (name, args.to_vec()),
        _ => {}
    }
    if SHELLS.contains(name.as_str()) {
        return (name, args.to_vec());
    }
    (String::new(), args.to_vec())
}

/// splitArgs fills `flags` and `positional`.
fn split_args(c: &mut Command) {
    let value_flags = tool_value_flags(&c.tool);
    let takes_value = |v: &[u8]| value_flags.is_some_and(|f| std::str::from_utf8(v).is_ok_and(|v| f.contains(v)));
    let mut end_of_flags = false;
    let mut i = 0;
    while i < c.args.len() {
        let w = c.args[i].clone();
        let v = w.value.as_str();
        let vb = v.as_bytes();
        if end_of_flags || !v.starts_with('-') || v == "-" || w.raw.starts_with('$') {
            c.positional.push(w.clone());
            i += 1;
            continue;
        }
        if v == "--" {
            end_of_flags = true;
            i += 1;
            continue;
        }
        let mut f = Flag { word: w.clone(), name: v.to_string(), value: None };
        let eq = v.find('=');
        if let Some(eq) = eq.filter(|&eq| eq > 0 && v.starts_with("--")) {
            f.name = v[..eq].to_string();
            f.value = Some(Arc::new(sub_word(&w, eq + 1)));
        } else if takes_value(vb) {
            if i + 1 < c.args.len() {
                i += 1;
                f.value = Some(c.args[i].clone());
            }
        } else if vb.len() > 2 && vb[1] != b'-' && takes_value(&vb[..2]) {
            // -rreq.txt
            f.name = super::byte_slice(v, 0, 2);
            f.value = Some(Arc::new(sub_word(&w, 2)));
        } else if vb.len() > 2 && vb[1] != b'-' && !v.contains('=') {
            // cluster like -yq, optionally ending in a value flag letter: -qr req.txt
            if takes_value(&[b'-', vb[vb.len() - 1]]) && i + 1 < c.args.len() {
                i += 1;
                f.value = Some(c.args[i].clone());
            }
        }
        c.flags.push(f);
        i += 1;
    }
}

/// subWord is the part of a word starting at byte i of its value (used for `--k=v` and `-kv`).
fn sub_word(w: &Word, i: usize) -> Word {
    let i = i.min(w.value.len());
    let value = super::byte_slice(&w.value, i, w.value.len());
    // expressions and variables are attributed to the value when it contains them
    let exprs = w.exprs.iter().filter(|e| value.contains(e.as_str())).cloned().collect();
    let vars = w.vars.iter().filter(|n| value.contains(n.as_str())).cloned().collect();
    Word {
        loc: w.loc,
        raw: w.raw.clone(),
        value,
        quoted: w.quoted,
        glob: w.glob,
        subst: w.subst,
        exprs,
        vars,
        ..Default::default()
    }
}

static RE_LAUNCHER_VERSION: LazyLock<Regex> =
    LazyLock::new(|| Regex::new(r"^-(?:[0-9][0-9.]*(?:-[0-9]+)?|V:[^\t\n\x0C\r ]+)$").unwrap());

/// pythonModule finds "-m MODULE" among the interpreter options of python, python3.12 or the py launcher and
/// returns the module and the arguments after it. The scan stops at the first thing which is not an option of the
/// interpreter: a script, -c (code), "--" or a word it cannot see through. The options come from `python --help`
/// (CPython 3.13):
///
/// ```text
/// flags without a value: -b -B -d -E -i -I -O -OO -P -q -R -s -S -u -v -x -V -h -? and clusters of them (-uBE)
/// options with a value:  -W arg, -X opt (also attached: -Wignore, -Xutf8, and at the end of a cluster: -uWignore)
/// long options:          --check-hash-based-pycs MODE takes a value, the others (--help, --version) do not
/// ```
///
/// The py launcher of Windows also takes -3, -3.12, -3-64 and -V:3.12 first.
fn python_module<'a>(name: &str, args: &'a [Arc<Word>]) -> Option<(String, &'a [Arc<Word>])> {
    let launcher = name.starts_with("py") && !name.starts_with("python");
    let mut i = 0;
    while i < args.len() {
        let w = &args[i];
        if w.dynamic() {
            return None;
        }
        let a = w.value.as_bytes();
        if a.len() < 2 || a[0] != b'-' || a == b"--" {
            return None; // a script, "-" (stdin) or the end of the options
        }
        if a.starts_with(b"--") {
            if a == b"--check-hash-based-pycs" {
                i += 1; // its value
            }
            i += 1;
            continue;
        }
        if launcher && RE_LAUNCHER_VERSION.is_match(&w.value) {
            i += 1;
            continue;
        }
        // A cluster of flags, which can end in an option with a value
        let mut j = 1;
        while j < a.len() {
            match a[j] {
                b'b' | b'B' | b'd' | b'E' | b'i' | b'I' | b'O' | b'P' | b'q' | b'R' | b's' | b'S' | b'u' | b'v'
                | b'x' | b'V' | b'h' | b'?' => {
                    j += 1;
                    continue;
                }
                b'W' | b'X' => {
                    if j == a.len() - 1 {
                        i += 1; // the value is the next word
                    }
                }
                b'm' => {
                    let module = super::byte_slice(&w.value, j + 1, a.len());
                    if !module.is_empty() {
                        return Some((module, &args[i + 1..]));
                    }
                    if i + 1 >= args.len() || args[i + 1].dynamic() {
                        return None;
                    }
                    return Some((args[i + 1].value.clone(), &args[(i + 2).min(args.len())..]));
                }
                _ => return None, // -c, an unknown option
            }
            break; // the rest of the word was the value
        }
        i += 1;
    }
    None
}
