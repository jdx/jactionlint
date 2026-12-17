//! exec.go: the commands which run text as code: a shell with `-c STRING`, an interpreter with an inline program
//! (`python -c`, `node -e`), and the commands which read code from their input. Like the rest of the module it only
//! describes the script; the rules decide what is dangerous.

use std::collections::HashSet;
use std::sync::{Arc, LazyLock};

use regex::Regex;

use super::command::{SHELLS, path_base, set};
use super::shellpipe::reads_stdin;
use super::{Command, Word};

/// launchers are the commands that start the program they are given as arguments, so that a shell among their
/// arguments runs.
static LAUNCHERS: LazyLock<HashSet<&str>> = LazyLock::new(|| {
    set(
        "docker podman nerdctl kubectl oc ssh nsenter chroot xargs env nohup timeout flock watch script parallel su runuser setsid unshare find lxc multipass vagrant sshpass exec",
    )
});

/// multicall are the programs that hold several: the first word that is not an option is the applet to run.
pub(super) static MULTICALL: LazyLock<HashSet<&str>> = LazyLock::new(|| set("busybox toybox"));

/// appletShells are the applets of busybox and toybox that are shells.
static APPLET_SHELLS: LazyLock<HashSet<&str>> = LazyLock::new(|| set("sh ash bash hush"));

fn shell_base(name: &str) -> String {
    let b = path_base(name);
    b.strip_suffix(".exe").map_or(b.clone(), str::to_string)
}

fn is_shell_name(name: &str) -> bool {
    let n = shell_base(name);
    SHELLS.contains(n.as_str()) && !MULTICALL.contains(n.as_str())
}

struct InlineFlags {
    interp: &'static str,
    name: Regex,
    flags: Regex,
}

/// inlineFlags lists, per interpreter, the options that take a program text as their next word.
static INLINE_FLAGS: LazyLock<Vec<InlineFlags>> = LazyLock::new(|| {
    [
        ("python", r"^(python|py)[0-9.]*$", r"^-[A-Za-z]*c$"),
        ("node", r"^(node|nodejs|bun)$", r"^(-e|-p|-pe|-ep|--eval|--print)$"),
        ("perl", r"^perl[0-9.]*$", r"^-[A-Za-z]*[eE]$"),
        ("ruby", r"^ruby[0-9.]*$", r"^-[A-Za-z]*e$"),
        ("php", r"^php[0-9.]*$", r"^-r$"),
        ("pwsh", r"^(?i:pwsh|powershell)$", r"^(?i:-c|-command)$"),
        ("lua", r"^(lua|luajit)[0-9.]*$", r"^-e$"),
        ("Rscript", r"^Rscript$", r"^-e$"),
    ]
    .into_iter()
    .map(|(interp, name, flags)| InlineFlags {
        interp,
        name: Regex::new(name).unwrap(),
        flags: Regex::new(flags).unwrap(),
    })
    .collect()
});

impl Command {
    /// ShellString returns the command string of `SHELL [options] -c STRING` among the words of the command, and the
    /// name of the shell. The shell does not have to be the command itself: `docker run img sh -c "..."`, `sudo bash
    /// -c "..."` and `xargs -I{} sh -c "..."` have one too. It returns None when there is none. The string that
    /// follows is what the shell parses as code, so the arguments after it (`_ "$BODY"`) do not count.
    pub fn shell_string(&self) -> Option<(String, Arc<Word>)> {
        if self.decl {
            return None;
        }
        for (i, w) in self.words.iter().enumerate() {
            if w.dynamic() || !is_shell_name(&w.value) {
                continue;
            }
            let name = self.name.as_str();
            if !self.is_name_word(w)
                && !LAUNCHERS.contains(name)
                && !(MULTICALL.contains(name) && i > 0 && self.is_name_word(&self.words[i - 1]))
            {
                continue; // `echo bash -c x` prints the words; `busybox sh -c x` names the applet that is a shell
            }
            if let Some(s) = shell_string_after(&self.words[i + 1..]) {
                return Some((shell_base(&w.value), s));
            }
        }
        None
    }

    /// shellApplet reports whether the command is busybox or toybox running a shell applet (`busybox sh -c ...`).
    fn shell_applet(&self) -> bool {
        if !MULTICALL.contains(self.name.as_str()) {
            return false;
        }
        for w in &self.args {
            if w.dynamic() {
                return false;
            }
            if w.value.starts_with('-') {
                continue;
            }
            return APPLET_SHELLS.contains(w.value.as_str());
        }
        false
    }

    /// ReadsStdin reports whether the shell, `eval`-like command or `source` reads the code it runs from its standard
    /// input: `sh`, `bash -s`, `bash -` and `source /dev/stdin` do, `bash file` and `bash -c cmd` do not.
    pub fn reads_stdin(&self) -> bool {
        reads_stdin(self)
    }

    /// IsShell reports whether the command is a shell (sh, bash, zsh, ...), which can run what it is given as code.
    pub fn is_shell(&self) -> bool {
        (SHELLS.contains(self.tool.as_str()) && !MULTICALL.contains(self.name.as_str())) || self.shell_applet()
    }

    /// ReplaceString returns the replacement string of `xargs -I STR` (`{}` for -i and --replace), "" when the
    /// command has none.
    pub fn replace_string(&self) -> String {
        if self.name != "xargs" {
            return String::new();
        }
        for (i, a) in self.args.iter().enumerate() {
            let v = a.value.as_str();
            if v == "-I" && i + 1 < self.args.len() {
                return self.args[i + 1].value.clone();
            } else if v.starts_with("-I") && v.len() > 2 {
                return v[2..].to_string();
            } else if v == "-i" || v == "--replace" {
                return "{}".to_string();
            } else if v.starts_with("-i") && v.len() > 2 && !v.starts_with("--") {
                return v[2..].to_string();
            } else if let Some(r) = v.strip_prefix("--replace=") {
                return r.to_string();
            }
        }
        String::new()
    }

    /// InlineCode returns the program text of an interpreter that is given on the command line (`python -c "..."`,
    /// `node -e "..."`, `perl -pe "..."`) and the name of the interpreter. It is None when the command has none.
    pub fn inline_code(&self) -> Option<(&'static str, Arc<Word>)> {
        if self.decl || self.name_word.is_none() || self.name.is_empty() {
            return None;
        }
        let start = self.words.iter().position(|w| self.is_name_word(w))?;
        let name = self.name.strip_suffix(".exe").unwrap_or(&self.name);
        for inline in INLINE_FLAGS.iter() {
            if !inline.name.is_match(name) {
                continue;
            }
            let words = &self.words[start + 1..];
            for (i, w) in words.iter().enumerate() {
                if w.dynamic() {
                    continue;
                }
                if inline.flags.is_match(&w.value) && i + 1 < words.len() {
                    return Some((inline.interp, words[i + 1].clone()));
                }
                if inline.interp == "node" && w.value.starts_with("--eval=") {
                    return Some((inline.interp, w.clone()));
                }
            }
        }
        None
    }
}

/// shellStringAfter walks the options of a shell and returns the word that `-c` takes.
fn shell_string_after(words: &[Arc<Word>]) -> Option<Arc<Word>> {
    let mut found_c = false;
    let mut i = 0;
    while i < words.len() {
        let w = &words[i];
        let v = w.value.as_str();
        if w.dynamic() && !v.starts_with('-') {
            return found_c.then(|| w.clone());
        }
        if !v.starts_with('-') && !v.starts_with('+') {
            return found_c.then(|| w.clone()); // without -c, a script file
        }
        if v == "--" || v == "-" {
            i += 1;
            continue;
        }
        if matches!(v, "-o" | "+o" | "-O" | "+O" | "--rcfile" | "--init-file") {
            i += 1; // the value
        } else if v.starts_with("--") {
            // --login, --norc, --posix ...
        } else if v.len() > 1 && v.starts_with('-') {
            if v[1..].contains('c') {
                found_c = true;
            }
            let last = v.as_bytes()[v.len() - 1];
            if last == b'o' || last == b'O' {
                i += 1;
            }
        }
        i += 1;
    }
    None
}
