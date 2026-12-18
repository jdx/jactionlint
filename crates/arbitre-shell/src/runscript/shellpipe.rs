//! shellpipe.go: downloads which are run by a shell.

use std::sync::Arc;

use super::command::SHELLS;
use super::{Command, Script, Word};

/// A download whose result is run by a shell without being stored or checked. The commands are indexes of
/// [`Script::commands`].
#[derive(Clone, Debug)]
pub struct ShellPipe {
    /// The curl or wget command.
    pub downloader: usize,
    /// The command which runs the download.
    pub shell: usize,
    /// How the download reaches the shell:
    ///
    /// - "pipe": `curl ... | sh`
    /// - "subst": `sh -c "$(curl ...)"`, `sh <(curl ...)`, `eval "$(curl ...)"`, `source <(curl ...)`
    pub form: &'static str,
    /// The first positional argument of the downloader: the URL (or, with --url, its value).
    pub url: Option<Arc<Word>>,
    /// The pipeline (an index of [`Script::pipelines`]) for the form "pipe".
    pub pipeline: Option<usize>,
}

fn is_downloader(c: &Command) -> bool {
    c.tool == "curl" || c.tool == "wget"
}

/// isShell returns whether the command runs a script from stdin or from its arguments: a shell, eval or source.
fn is_shell(c: &Command) -> bool {
    SHELLS.contains(c.tool.as_str()) || c.tool == "eval" || c.tool == "source" || c.tool == "."
}

fn download_url(c: &Command) -> Option<Arc<Word>> {
    if let Some(v) = c.flag_values(&["--url"]).into_iter().next() {
        return Some(v);
    }
    c.positional
        .iter()
        .find(|w| w.value.contains("://") || w.value.starts_with('$') || !w.value.starts_with('-'))
        .cloned()
}

impl Script {
    /// ShellPipes returns the downloads which are piped or substituted into a shell, in source order.
    ///
    /// ```text
    /// curl -fsSL https://example.com/install.sh | sh
    /// wget -qO- https://example.com/install.sh | sudo bash -s -- -y
    /// bash -c "$(curl -fsSL https://example.com/install.sh)"
    /// bash <(curl -fsSL https://example.com/install.sh)
    /// ```
    ///
    /// A pipe into a shell which reads a file (`curl ... | bash script.sh`) or only runs a command (`curl ... | sh
    /// -c 'cat'`) is not reported.
    pub fn shell_pipes(&self) -> Vec<ShellPipe> {
        let mut out = Vec::new();
        for (pi, p) in self.pipelines.iter().enumerate() {
            for i in 1..p.stages.len() {
                for &shi in &p.stages[i].commands {
                    let sh = &self.commands[shi];
                    if !is_shell(sh) || sh.pipeline != Some(pi) || sh.stage != i || !reads_stdin(sh) {
                        continue;
                    }
                    for st in &p.stages[..i] {
                        for &d in &st.commands {
                            if is_downloader(&self.commands[d]) {
                                out.push(ShellPipe {
                                    downloader: d,
                                    shell: shi,
                                    form: "pipe",
                                    url: download_url(&self.commands[d]),
                                    pipeline: Some(pi),
                                });
                            }
                        }
                    }
                }
            }
        }
        for c in &self.commands {
            if !is_shell(c) {
                continue;
            }
            let dash = c.has_flag(&["-c"]);
            for w in &c.words {
                if !w.subst || (!w.proc_subst && !dash && c.tool != "eval" && c.tool != "source" && c.tool != ".") {
                    continue;
                }
                for &d in &w.subs {
                    if is_downloader(&self.commands[d]) {
                        out.push(ShellPipe {
                            downloader: d,
                            shell: c.index,
                            form: "subst",
                            url: download_url(&self.commands[d]),
                            pipeline: None,
                        });
                    }
                }
            }
        }
        out.sort_by_key(|p| self.commands[p.shell].loc.offset);
        out
    }
}

/// readsStdin: `sh`, `bash -s`, `bash -` and `sh -e` run the script from stdin, `bash file` and `bash -c cmd` do
/// not. eval and source never read stdin (source /dev/stdin is the exception, and handled as a file).
pub(super) fn reads_stdin(c: &Command) -> bool {
    match c.tool.as_str() {
        "eval" => return false,
        "source" | "." => return c.positional.iter().any(|w| w.value == "/dev/stdin" || w.value == "/dev/fd/0"),
        _ => {}
    }
    if c.has_flag(&["-c"]) {
        return false;
    }
    let mut pos = c.positional.as_slice();
    if c.name == "busybox" || c.name == "toybox" {
        // The first word is the applet: `busybox sh` is a shell, `busybox cat` is not
        let Some(first) = pos.first() else {
            return false;
        };
        match first.value.as_str() {
            "sh" | "ash" | "bash" => pos = &pos[1..],
            _ => return false,
        }
    }
    if pos.iter().any(|w| w.value == "-") {
        return true;
    }
    pos.is_empty() || c.has_flag(&["-s"])
}
