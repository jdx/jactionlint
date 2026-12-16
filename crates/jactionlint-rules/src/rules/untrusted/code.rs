//! What "runs the code" means for the untrusted rules (untrusted_helpers.go): the commands that run what is in the
//! workspace, the directories of a checkout or a download, and the scripts that validate data.

use std::sync::{Arc, LazyLock};

use jactionlint_shell::runscript::{Command, Word};
use jactionlint_workflow::ast::{Exec, Step};
use jactionlint_workflow::uses::{UsesKind, UsesRef};
use regex::Regex;

use super::workspace_actions::workspace_action_runs;
use crate::support::run_context::analyze_run;

/// `nonExecutingCommands`: commands that read, move, print or fetch files without running them.
fn non_executing_command(name: &str) -> bool {
    matches!(
        name,
        "echo" | "printf" | "cat" | "ls" | "grep" | "egrep" | "fgrep" | "sed" | "awk" | "find" | "test" | "[" | "[["
            | "cp" | "mv" | "rm" | "mkdir" | "touch" | "chmod" | "chown" | "tar" | "unzip" | "zip" | "gzip" | "gunzip"
            | "jq" | "yq" | "git" | "gh" | "curl" | "wget" | "true" | "false" | "sleep" | "cd" | "pwd" | "export"
            | "set" | "unset" | "head" | "tail" | "wc" | "sort" | "uniq" | "diff" | "date" | "tr" | "cut"
            | "basename" | "dirname" | "realpath" | "readlink" | "sha256sum" | "sha1sum" | "md5sum" | "shasum" | "ln"
            | "stat" | "du" | "df" | "which" | "type" | "read" | "local" | "declare" | "readonly" | "shift" | "exit"
            | "return" | "printenv" | "tee" | "mktemp" | "rsync" | "xz" | "bzip2" | "7z" | "7za" | "file" | "column"
            | "nl" | "paste" | "comm" | "join" | "split" | "tac" | "rev" | "id" | "whoami" | "uname" | "hostname"
            | "env" | "trap" | "wait"
            // shell keywords and builtins that never start a program
            | "break" | "continue" | "compgen" | "complete" | "alias" | "unalias" | "let" | "getopts" | "hash"
            | "umask" | "ulimit" | "typeset" | "jobs" | "bg" | "fg" | "disown" | "dirs" | "popd" | "pushd"
            | "history" | "mapfile" | "readarray" | "caller" | "enable" | "shopt" | "bind" | ":" | "{" | "}" | "!"
            // programs that print, convert or count data
            | "xxd" | "od" | "hexdump" | "base64" | "strings" | "seq" | "expr" | "nproc" | "tput" | "yes" | "sync"
            | "lsb_release" | "fold" | "fmt" | "iconv" | "less" | "more" | "ps" | "free" | "lscpu" | "cmp"
            | "ssh-keyscan" | "ping" | "nslookup" | "dig" | "systemctl" | "service" | "update-ca-certificates"
            | "ldconfig"
    )
}

/// `packageInstallers`: the system package managers. They run no code of the workspace unless a package file of it
/// is installed.
fn package_installer(name: &str) -> bool {
    matches!(name, "apt-get" | "apt" | "apt-cache" | "aptitude" | "dpkg" | "dnf" | "yum" | "apk" | "zypper" | "pacman")
}

/// `runsFromOtherDir`: the command is an interpreter that runs a script from outside the directory, so the directory
/// is only data in its arguments: `python3 base/check.py pr-head`.
pub fn runs_from_other_dir(c: &Command, dir: &str) -> bool {
    if dir.is_empty() || !c.wrappers.is_empty() {
        return false;
    }
    if !matches!(c.name.as_str(), "python" | "python3" | "node" | "ruby" | "perl" | "bash" | "sh" | "deno") {
        return false;
    }
    if c.has_flag(&["-m", "-c", "-e", "-p", "-r", "-i", "--eval", "--import", "--require"]) {
        return false;
    }
    let Some(p) = c.positional.first() else { return false };
    if p.dynamic() {
        return false;
    }
    let script = normalize_dir(&p.value);
    !script.is_empty() && !script.starts_with('-') && !word_is_under(Some(p), dir)
}

/// `commandRunsCode`: the command may run code that is in the workspace: a script, a program, an interpreter, a build
/// tool.
pub fn command_runs_code(c: &Command) -> bool {
    let Some(nw) = &c.name_word else { return false };
    if c.name.is_empty() || nw.dynamic() {
        return true; // the command is not known
    }
    if nw.value.contains('/') {
        return true; // ./script.sh, build/tool
    }
    if package_installer(&c.name) {
        // a package file of the workspace
        return c.words.iter().any(|w| w.value.contains('/') || w.value.ends_with(".deb") || w.value.ends_with(".rpm"));
    }
    if c.name == "enable" {
        // `enable -f ./lib.so name` loads a shared object, whose code then runs in the shell
        for a in &c.args {
            if !a.dynamic() && a.value.starts_with('-') && !a.value.starts_with("--") && a.value.contains('f') {
                return true;
            }
        }
    }
    if c.name == "find" && find_programs(c, None).iter().any(|p| command_runs_code(&p.command)) {
        return true;
    }
    if non_executing_command(&c.name) {
        return workspace_file_of(c).is_some() || awk_starts_commands(c);
    }
    true
}

/// A program that `find` starts for the files it finds.
struct FindProgram {
    command: Command,
    /// `-execdir` or `-okdir`: the program runs in the directory of the file.
    in_file_dir: bool,
}

/// The programs that `find` starts with `-exec`, `-execdir`, `-ok` and `-okdir`: `find pr -name '*.sh' -exec sh {}
/// \;` runs the scripts. The words of a program end at `;`, or at `+` after `{}`. `{}` is replaced by `found` when it
/// is given, the path of a file the program is run on. v2 counts no `find` as running code.
fn find_programs(c: &Command, found: Option<&str>) -> Vec<FindProgram> {
    let mut out = Vec::new();
    let mut args = c.args.iter();
    while let Some(a) = args.next() {
        if a.dynamic() || !matches!(a.value.as_str(), "-exec" | "-execdir" | "-ok" | "-okdir") {
            continue;
        }
        let mut words = Vec::new();
        let mut after_braces = false;
        for w in args.by_ref() {
            if !w.dynamic() && (w.value == ";" || (w.value == "+" && after_braces)) {
                break;
            }
            after_braces = w.value == "{}";
            match found {
                Some(f) if w.value.contains("{}") => {
                    let mut r = w.as_ref().clone();
                    r.value = r.value.replace("{}", f);
                    words.push(Arc::new(r));
                }
                _ => words.push(w.clone()),
            }
        }
        if !words.is_empty() {
            let loc = words[0].loc;
            out.push(FindProgram { command: Command::from_words(words, loc), in_file_dir: a.value.ends_with("dir") });
        }
    }
    out
}

/// `find` runs code of the directory: a program it starts may run code, and is given files of the directory or names
/// it. The files are of the directory when `find` looks in it or above it (`find . -exec sh {} \;` from the workspace
/// reaches the scripts of `pr`). `wd` is the working directory of the step. Not in v2.
pub fn find_runs_code_from(c: &Command, dir: &str, wd: &str) -> bool {
    let reaches = find_reaches(c, dir, wd);
    let found = reaches.then(|| format!("{dir}/{{}}"));
    find_programs(c, found.as_deref()).iter().any(|p| {
        if !command_runs_code(&p.command) {
            return false;
        }
        if reaches && p.in_file_dir {
            return true; // it runs in the directory
        }
        if let Some(f) = workspace_file_of(&p.command) {
            return word_is_under(Some(&f), dir);
        }
        command_touches(&p.command, dir) && !runs_from_other_dir(&p.command, dir)
    })
}

/// The starting points of `find` (the words before the expression, "." when there is none) are in the directory or
/// above it, and `-maxdepth` lets it reach the files of the directory. A starting point that is not known, absolute or
/// out of the workspace does not.
fn find_reaches(c: &Command, dir: &str, wd: &str) -> bool {
    let args = &c.args;
    let mut i = 0;
    // the options before the starting points: -H, -L, -P, -D debugopts and -Olevel
    while let Some(w) = args.get(i) {
        match w.value.as_str() {
            _ if w.dynamic() => break,
            "-H" | "-L" | "-P" => i += 1,
            "-D" => i += 2,
            v if v.starts_with("-O") => i += 1,
            _ => break,
        }
    }
    let mut starts = Vec::new();
    while let Some(w) = args.get(i) {
        if !w.dynamic() && (w.value.starts_with('-') || matches!(w.value.as_str(), "(" | "!" | ",")) {
            break;
        }
        starts.push(w.clone());
        i += 1;
    }
    let mut max_depth = None;
    for (j, w) in args.iter().enumerate().skip(i) {
        if !w.dynamic() && w.value == "-maxdepth" {
            max_depth = args.get(j + 1).filter(|d| !d.dynamic()).and_then(|d| d.value.parse::<usize>().ok());
        }
    }
    let start_dir = |w: &Word| -> Option<String> {
        let v = w.value.replace('\\', "/");
        let v = v.trim_end_matches('/');
        if matches!(v, "$GITHUB_WORKSPACE" | "${GITHUB_WORKSPACE}" | "${{ github.workspace }}") {
            return Some(String::new());
        }
        let in_workspace = ["$GITHUB_WORKSPACE/", "${{ github.workspace }}/"].iter().any(|p| v.starts_with(p));
        if w.dynamic() && !in_workspace {
            return None;
        }
        let rel = normalize_dir(v);
        if rel.starts_with(['/', '~', '$']) || rel == ".." || rel.starts_with("../") || rel.contains("/../") {
            return None;
        }
        Some(match (in_workspace || wd.is_empty(), rel.is_empty()) {
            (true, _) => rel,
            (false, true) => wd.to_string(),
            (false, false) => format!("{wd}/{rel}"),
        })
    };
    if starts.is_empty() {
        let mut dot = Word::default();
        dot.value = ".".to_string();
        dot.raw = dot.value.clone();
        starts.push(Arc::new(dot));
    }
    starts.iter().filter_map(|w| start_dir(w)).any(|s| {
        if under_dir(&s, dir) {
            return max_depth.is_none() || max_depth > Some(0) || s != dir;
        }
        // above the directory: its files are one level below it
        let Some(rest) = (if s.is_empty() { Some(dir) } else { dir.strip_prefix(&format!("{s}/")) }) else {
            return false;
        };
        max_depth.is_none_or(|m| m > rest.split('/').filter(|p| !p.is_empty()).count())
    })
}

/// `awk` runs an inline program that starts commands: `system(...)`, `cmd | getline`, `print | cmd` or a coprocess
/// (`|&`). The program is written in the workflow, but what it starts may be code of the workspace: `awk 'BEGIN {
/// system("sh ./payload.sh") }'`. Strings and comments of the program are skipped. Not in v2.
fn awk_starts_commands(c: &Command) -> bool {
    matches!(c.name.as_str(), "awk" | "gawk" | "mawk" | "nawk")
        && c.args.iter().any(|w| awk_program_starts_commands(&w.value))
}

fn awk_program_starts_commands(prog: &str) -> bool {
    let b = prog.as_bytes();
    let ident = |c: u8| c.is_ascii_alphanumeric() || c == b'_';
    let word_at = |i: usize, w: &str| {
        b[i..].starts_with(w.as_bytes())
            && (i == 0 || !ident(b[i - 1]))
            && b.get(i + w.len()).is_none_or(|&c| !ident(c))
    };
    let skip_space = |mut i: usize| {
        while i < b.len() && (b[i] == b' ' || b[i] == b'\t') {
            i += 1;
        }
        i
    };
    let mut in_print = false; // in a print or printf statement
    let mut i = 0;
    while i < b.len() {
        match b[i] {
            b'"' => {
                i += 1;
                while i < b.len() && b[i] != b'"' {
                    i += if b[i] == b'\\' { 2 } else { 1 };
                }
            }
            b'#' => {
                while i < b.len() && b[i] != b'\n' {
                    i += 1;
                }
                continue;
            }
            b';' | b'{' | b'}' | b'\n' => in_print = false,
            b'|' if b.get(i + 1) == Some(&b'|') => i += 1, // ||
            b'|' => {
                let j = skip_space(i + 1);
                if b.get(i + 1) == Some(&b'&') || in_print || word_at(j, "getline") {
                    return true;
                }
            }
            _ if word_at(i, "system") && b.get(skip_space(i + 6)) == Some(&b'(') => return true,
            _ if word_at(i, "print") || word_at(i, "printf") => in_print = true,
            _ => {}
        }
        i += 1;
    }
    false
}

/// `tarValued`: the short options of tar that take a value.
const TAR_VALUED: &str = "fCTXbLHIVKNs";

/// `workspaceFileOf`: the file of the workspace that makes a command run it, `None` if there is none. It is for a
/// command that normally only reads files and runs, or lets a file of the workspace write anywhere, because of an
/// option: `sed -f script.sed` and `awk -f prog.awk` run the program of the file, `tar -xPf a.tar` keeps absolute and
/// `..` names so that the archive overwrites files of the runner, and so does `unzip -: a.zip`.
pub fn workspace_file_of(c: &Command) -> Option<Word> {
    match c.name.as_str() {
        // -i takes its suffix attached to the option, -e a script and -l a number
        "sed" | "gsed" => workspace_file(option_value(&c.args, b'f', "file", "efl", "i", false)),
        "awk" | "gawk" | "mawk" | "nawk" => workspace_file(option_value(&c.args, b'f', "file", "FvfeEilW", "", false)),
        "tar" | "gtar" | "bsdtar" => {
            let extracts = has_option(&c.args, b'x', "extract", TAR_VALUED, "", true)
                || has_option(&c.args, b'x', "get", TAR_VALUED, "", true);
            if !extracts || !has_option(&c.args, b'P', "absolute-names", TAR_VALUED, "", true) {
                return None;
            }
            workspace_file(option_value(&c.args, b'f', "file", TAR_VALUED, "", true))
        }
        "unzip" => {
            // -: keeps `../` in the names of the entries. The archive is the first word that is not an option.
            let keeps = c.args.iter().any(|w| {
                let v = w.value.as_bytes();
                !w.dynamic() && v.len() > 1 && v[0] == b'-' && v[1] != b'-' && w.value.contains(':')
            });
            if !keeps {
                return None;
            }
            let mut i = 0;
            while i < c.args.len() {
                let w = &c.args[i];
                if w.dynamic() || !w.value.starts_with('-') {
                    return workspace_file(Some(w.as_ref().clone()));
                }
                if w.value == "-d" || w.value == "-P" {
                    i += 1; // the directory or the password
                }
                i += 1;
            }
            None
        }
        _ => None,
    }
}

/// `optionValue`: the value of the option in a command line, `None` if it is not given or has no value. See
/// [`scan_options`].
fn option_value(
    args: &[Arc<Word>],
    short: u8,
    long: &str,
    valued: &str,
    attached: &str,
    old_style: bool,
) -> Option<Word> {
    let long = format!("--{long}");
    scan_options(args, valued, attached, old_style)
        .into_iter()
        .filter(|(name, _)| name.as_bytes() == [short] || *name == long)
        .find_map(|(_, v)| v)
}

/// `hasOption`: the short letter or the long option is given, see [`option_value`].
fn has_option(args: &[Arc<Word>], short: u8, long: &str, valued: &str, attached: &str, old_style: bool) -> bool {
    let long = format!("--{long}");
    scan_options(args, valued, attached, old_style).iter().any(|(name, _)| name.as_bytes() == [short] || *name == long)
}

/// `scanOptions`: the options of a command line, in order: the letter for a short option (with its value when it
/// takes one), "--name" for a long option (with the value of `--name=value` or `--file value`). `valued` are the
/// letters of the short options that take a value, the rest of the cluster or the next word; `attached` the ones
/// whose value is only the rest of the cluster (`sed -i.bak`). `old_style` accepts a first word without a dash, like
/// `tar xf a.tar`. The scan stops at "--". A word that is computed is skipped.
fn scan_options(args: &[Arc<Word>], valued: &str, attached: &str, old_style: bool) -> Vec<(String, Option<Word>)> {
    let mut out = Vec::new();
    let mut i = 0;
    while i < args.len() {
        let w = &args[i];
        if w.dynamic() {
            i += 1;
            continue;
        }
        let a = w.value.as_bytes();
        if a == b"--" {
            break;
        }
        if a.starts_with(b"--") {
            let (name, has_val) = match w.value.find('=') {
                Some(k) => (&w.value[..k], true),
                None => (w.value.as_str(), false),
            };
            let mut v = None;
            if has_val {
                v = sub_word_of(w, name.len() + 1);
            } else if name == "--file" && i + 1 < args.len() {
                v = Some(args[i + 1].as_ref().clone());
                i += 1;
            }
            out.push((name.to_string(), v));
        } else if (a.first() == Some(&b'-') && a.len() > 1) || (old_style && i == 0 && !a.is_empty() && a[0] != b'/') {
            let start = usize::from(a[0] == b'-');
            let mut j = start;
            while j < a.len() {
                let l = a[j];
                let name = (l as char).to_string();
                if attached.as_bytes().contains(&l) {
                    out.push((name, sub_word_of(w, j + 1)));
                    break;
                } else if valued.as_bytes().contains(&l) {
                    let mut v = None;
                    if j + 1 < a.len() {
                        v = sub_word_of(w, j + 1);
                    } else if i + 1 < args.len() {
                        v = Some(args[i + 1].as_ref().clone());
                        i += 1;
                    }
                    out.push((name, v));
                    break;
                } else {
                    out.push((name, None));
                }
                j += 1;
            }
        }
        i += 1;
    }
    out
}

/// `subWordOf`: the part of a word from byte `i` of its value, as a word, `None` if nothing is left.
fn sub_word_of(w: &Word, i: usize) -> Option<Word> {
    if i >= w.value.len() {
        return None;
    }
    let mut v = w.clone();
    // Go slices the bytes; a cut inside a character keeps the bytes that are left, which are not text in Rust
    v.value = String::from_utf8_lossy(&w.value.as_bytes()[i..]).into_owned();
    v.raw = v.value.clone();
    Some(v)
}

/// `workspaceFile`: the word when it names a file of the workspace, `None` otherwise. See [`is_workspace_file`].
fn workspace_file(w: Option<Word>) -> Option<Word> {
    w.filter(is_workspace_file)
}

/// `isWorkspaceFile`: the word names a file of the workspace: a relative path, ./x, or a path below
/// $GITHUB_WORKSPACE. An absolute path, "-", a path that starts with a variable (`$RUNNER_TEMP/x`) or goes up
/// (`../x`) is not known to be one.
fn is_workspace_file(w: &Word) -> bool {
    let mut v = w.value.replace('\\', "/");
    for p in ["${{ github.workspace }}/", "$GITHUB_WORKSPACE/", "${GITHUB_WORKSPACE}/"] {
        if let Some(rest) = v.strip_prefix(p) {
            v = rest.to_string();
        }
    }
    !(v.is_empty()
        || v == "-"
        || v.starts_with('/')
        || v.starts_with('~')
        || v.starts_with('$')
        || v.starts_with('-')
        || v == ".."
        || v.starts_with("../")
        || v.contains("/../"))
}

/// `normalizeDir`: the path of a checkout or a download as a relative directory, "" for the workspace root.
pub fn normalize_dir(p: &str) -> String {
    let p = p.trim_matches(super::conditions::go_space).replace('\\', "/"); // Windows runners
    let mut p = p.as_str();
    p = p.strip_prefix("${{ github.workspace }}/").unwrap_or(p);
    p = p.strip_prefix("$GITHUB_WORKSPACE/").unwrap_or(p);
    while let Some(rest) = p.strip_prefix("./") {
        p = rest;
    }
    let p = p.trim_end_matches('/');
    if p == "." { String::new() } else { p.to_string() }
}

/// `wordIsUnder`: the word names the directory or something below it.
pub fn word_is_under(w: Option<&Word>, dir: &str) -> bool {
    let Some(w) = w else { return false };
    if dir.is_empty() {
        return false;
    }
    let v = normalize_dir(&w.value);
    v == dir || v.starts_with(&format!("{dir}/"))
}

/// `commandTouches`: the command or the directory it runs in refers to the directory.
pub fn command_touches(c: &Command, dir: &str) -> bool {
    c.words.iter().any(|w| word_is_under(Some(w), dir))
}

/// `stepWorkdir`: the working directory of a run step, normalized.
pub fn step_workdir(s: &Step) -> String {
    match &s.exec {
        Some(Exec::Run(e)) => e.working_directory.as_ref().map_or_else(String::new, |w| normalize_dir(&w.value)),
        _ => String::new(),
    }
}

/// `dir` is the directory itself or below it, `dir` not being the workspace.
pub fn under_dir(p: &str, dir: &str) -> bool {
    p == dir || p.starts_with(&format!("{dir}/"))
}

/// `quoteName`: the name of the command in double quotes, "a command" when it is not known.
pub fn quote_name(c: &Command) -> String {
    let name = if c.name.is_empty() { "a command" } else { c.name.as_str() };
    format!("\"{name}\"")
}

/// `stepRunsCode`: the step may run code from the directory ("" is the whole workspace), and how. A run step whose
/// script cannot be analyzed counts as running code. The commands of the script that start before `after` (an offset
/// in the script) are ignored.
pub fn step_runs_code(s: &Step, dir: &str, after: usize) -> Option<String> {
    match &s.exec {
        Some(Exec::Action(e)) => {
            let uses = e.uses.as_ref()?;
            if uses.contains_expression() {
                return None;
            }
            let u = UsesRef::parse(&uses.value);
            if u.kind == UsesKind::Local {
                // An action below the directory of the checkout is code of the checkout. With a checkout in a
                // subdirectory, an action elsewhere in the workspace is not.
                let v = normalize_dir(&uses.value);
                if !dir.is_empty() && !under_dir(&v, dir) {
                    return None;
                }
                return Some(format!("the local action {}", uses.value));
            }
            if u.kind == UsesKind::Action && workspace_action_runs(e, &u) {
                if !dir.is_empty() {
                    return None;
                }
                return Some(u.canonical_name());
            }
            None
        }
        Some(Exec::Run(e)) => {
            let run = e.run.as_ref()?;
            let wd = step_workdir(s);
            let Some(analyzed) = analyze_run(Some(e)) else {
                if after > 0 {
                    return None;
                }
                // The script is not bash, so its commands are not known: look for the directory in the text
                if !dir.is_empty() && !under_dir(&wd, dir) && !run.value.replace('\\', "/").contains(dir) {
                    return None;
                }
                return Some("a script that is not bash".to_string());
            };
            let script = &analyzed.script;
            let mut in_dir = !dir.is_empty() && under_dir(&wd, dir);
            for c in &script.commands {
                if !dir.is_empty()
                    && (c.name == "cd" || c.name == "pushd")
                    && c.positional.first().is_some_and(|p| word_is_under(Some(p), dir))
                {
                    in_dir = true; // the commands after it run in the directory
                    continue;
                }
                if c.loc.offset < after || !command_runs_code(c) {
                    continue;
                }
                if !dir.is_empty() && !in_dir {
                    if c.name == "find" {
                        if !find_runs_code_from(c, dir, &wd) {
                            continue;
                        }
                    } else if let Some(f) = workspace_file_of(c) {
                        // the file of the option is what runs: data of the checkout in the arguments is not
                        if !word_is_under(Some(&f), dir) {
                            continue;
                        }
                    } else if !command_touches(c, dir) || runs_from_other_dir(c, dir) {
                        continue;
                    }
                }
                return Some(quote_name(c));
            }
            None
        }
        _ => None,
    }
}

static VALIDATION_RE: LazyLock<Regex> = LazyLock::new(|| {
    // Go's \b, \s are ASCII
    let s = r"[\t\n\f\r ]";
    let b = r"(?-u:\b)";
    Regex::new(&format!(
        r"=~|{b}grep{b}[^\n|;&]*{s}-[a-zA-Z]*[ExPwo]|{b}grep{b}[^\n|;&]*{s}-e{b}|sha(1|256|512)sum{b}[^\n]*(-c|--check)|{b}shasum{b}[^\n]*(-c|--check)|gh{s}+attestation{s}+verify|cosign{s}+verify|gpg{s}+--verify|minisign{s}+-V|{b}jq{b}[^\n]*{s}-e{b}|{s}-(eq|ne|gt|ge|lt|le){s}|{b}case{b}[^\n]*{b}in{b}|tr{s}+-[a-z]*d|isdigit|isnumeric"
    ))
    .unwrap()
});

/// `scriptValidates`: the run script checks or sanitizes data: a regular expression match, a checksum or signature
/// verification, a numeric comparison or deleting characters.
pub fn script_validates(s: &Step) -> bool {
    matches!(&s.exec, Some(Exec::Run(e)) if e.run.as_ref().is_some_and(|r| VALIDATION_RE.is_match(&r.value)))
}

#[cfg(test)]
mod tests {
    use super::*;
    use jactionlint_shell::runscript::analyze;

    fn first(script: &str) -> Command {
        analyze(script, "").unwrap().commands.into_iter().next().unwrap()
    }

    #[test]
    fn workspace_files_of_options() {
        let f = |s: &str| workspace_file_of(&first(s)).map(|w| w.value);
        assert_eq!(f("sed -n -f scripts/fix.sed input.txt").as_deref(), Some("scripts/fix.sed"));
        assert_eq!(f("sed -nf ./fix.sed input.txt").as_deref(), Some("./fix.sed"));
        assert_eq!(f("sed -i.conf -e 's/a/b/' version.txt"), None);
        assert_eq!(f("sed -f /tmp/fix.sed version.txt"), None);
        assert_eq!(f("awk -F: -v x=1 -f tools/sum.awk data.txt").as_deref(), Some("tools/sum.awk"));
        assert_eq!(f("awk -F: '{ print $1 }' data.txt"), None);
        assert_eq!(f("tar -xPf a.tar").as_deref(), Some("a.tar"));
        assert_eq!(f("tar xPf a.tar").as_deref(), Some("a.tar"));
        assert_eq!(f("tar -xf a.tar"), None);
        assert_eq!(f("tar --extract --absolute-names --file=b.tar").as_deref(), Some("b.tar"));
        assert_eq!(f("unzip -: -d out a.zip").as_deref(), Some("a.zip"));
        assert_eq!(f("unzip a.zip"), None);
    }

    #[test]
    fn directories() {
        assert_eq!(normalize_dir(" ./././pr/ "), "pr");
        assert_eq!(normalize_dir("${{ github.workspace }}/pr"), "pr");
        assert_eq!(normalize_dir("."), "");
        assert_eq!(normalize_dir("a\\b"), "a/b");
    }

    #[test]
    fn commands_that_run_code() {
        assert!(command_runs_code(&first("npm ci")));
        assert!(command_runs_code(&first("./build.sh")));
        assert!(!command_runs_code(&first("echo hi")));
        assert!(!command_runs_code(&first("apt-get install -y jq")));
        assert!(command_runs_code(&first("apt-get install ./pkg.deb")));
        assert!(command_runs_code(&first("enable -f ./mod.so mod")));
        assert!(!command_runs_code(&first("enable -n test")));
        assert!(command_runs_code(&first(r"find pr -name '*.sh' -exec sh {} \;")));
        assert!(command_runs_code(&first(r"find pr -type f -execdir ./run {} +")));
        assert!(command_runs_code(&first(r#"find pr -ok "$PROG" {} \;"#)));
        assert!(!command_runs_code(&first(r"find pr -name '*.sh' -exec chmod +x {} \;")));
        assert!(!command_runs_code(&first("find pr -name '*.sh'")));
        // the program of find is resolved like a command of the script: wrappers, options that run a file
        assert!(command_runs_code(&first(r"find pr -exec env sh {} \;")));
        assert!(command_runs_code(&first(r"find pr -exec sudo -E ./run {} +")));
        assert!(command_runs_code(&first(r"find pr -exec sed -f script.sed {} \;")));
        assert!(command_runs_code(&first(r"find pr -name x -exec cat {} \; -exec {} \;")));
        assert!(!command_runs_code(&first(r"find pr -exec env chmod +x {} \;")));
        assert!(!command_runs_code(&first(r"find pr -exec sed -i -e s/a/b/ {} +")));
        // an inline awk program that starts commands
        assert!(command_runs_code(&first(r#"awk 'BEGIN { system("sh ./payload.sh") }'"#)));
        assert!(command_runs_code(&first(r#"awk '{ "./tool " $1 | getline out; print out }' list"#)));
        assert!(command_runs_code(&first(r#"gawk '{ print $0 | "sh" }' cmds"#)));
        assert!(command_runs_code(&first(r#"gawk 'BEGIN { "./srv" |& getline x }'"#)));
        assert!(!command_runs_code(&first(r#"awk -F'|' '/a|b/ && x || y { print $1 }' data"#)));
        assert!(!command_runs_code(&first(r#"awk '{ printf "%s|%s\n", $1, $2 }' data"#)));
        assert!(!command_runs_code(&first(r#"awk '{ systems += $1 } # system("x")' data"#)));
        assert!(runs_from_other_dir(&first("python3 base/check.py pr"), "pr"));
        assert!(!runs_from_other_dir(&first("python3 pr/check.py"), "pr"));
    }

    /// What a run step runs of a checkout in `dir`.
    fn runs_from(run: &str, workdir: Option<&str>, dir: &str) -> Option<String> {
        let wd = workdir.map(|w| format!("        working-directory: {w}\n")).unwrap_or_default();
        let run = run.replace('\n', "\n          ");
        let src = format!(
            "on: push\njobs:\n  j:\n    runs-on: ubuntu-latest\n    steps:\n      - run: |\n          {run}\n{wd}"
        );
        let w = jactionlint_workflow::parse(&src).0.expect("the workflow parses");
        let job = w.jobs.as_ref().unwrap().values().next().unwrap();
        step_runs_code(&job.steps.as_ref().unwrap()[0], dir, 0)
    }

    #[test]
    fn find_from_above_a_checkout() {
        // find looks in the directory or above it, and the program runs what it finds
        assert!(runs_from(r"find . -name '*.sh' -exec sh {} \;", None, "pr").is_some());
        assert!(runs_from(r"find -name '*.sh' -exec sh {} \;", None, "pr").is_some());
        assert!(runs_from(r"find -L . -exec ./run {} +", None, "sub/pr").is_some());
        assert!(runs_from(r#"find "$GITHUB_WORKSPACE" -exec sh {} \;"#, None, "pr").is_some());
        assert!(runs_from(r"find pr/scripts -exec sh {} \;", None, "pr").is_some());
        assert!(runs_from(r"find . -exec sh {} \;", Some("sub"), "sub/pr").is_some());
        assert!(runs_from(r"find . -maxdepth 2 -exec sh {} \;", None, "pr").is_some());
        assert!(runs_from(r"find . -execdir sh run.sh \;", None, "pr").is_some());
        // the program names the directory
        assert!(runs_from(r"find base -exec sh pr/run.sh {} \;", None, "pr").is_some());
        assert!(runs_from(r"find base -exec sed -f pr/x.sed {} \;", None, "pr").is_some());
        // it does not reach the directory, or what it finds is only data
        assert!(runs_from(r"find base -exec sh {} \;", None, "pr").is_none());
        assert!(runs_from(r"find . -maxdepth 1 -exec sh {} \;", None, "pr").is_none());
        assert!(runs_from(r"find . -exec sh {} \;", Some("base"), "pr").is_none());
        assert!(runs_from(r"find /tmp -exec sh {} \;", None, "pr").is_none());
        assert!(runs_from(r"find . -name '*.sh' -exec chmod +x {} \;", None, "pr").is_none());
        assert!(runs_from(r"find pr -exec python3 base/check.py {} \;", None, "pr").is_none());
        assert!(runs_from(r"find pr -exec sed -f base/x.sed {} \;", None, "pr").is_none());
        // a checkout at the root of the workspace
        assert!(runs_from(r"find . -exec env sh {} \;", None, "").is_some());
    }
}
