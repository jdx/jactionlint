//! The "shellcheck" mapping of the configuration (config_shellcheck.go).

use jactionlint_core::gofmt::go_quote;
use jactionlint_yaml::Node;

use crate::construct::Ctor;
use crate::gopath;

/// `shellcheckDefaultExcludes`: the codes which jactionlint passes to `--exclude` by default.
pub const SHELLCHECK_DEFAULT_EXCLUDES: &[&str] =
    &["SC1091", "SC2194", "SC2050", "SC2153", "SC2154", "SC2157", "SC2043"];

pub(crate) const SHELLCHECK_CONFIG_KEYS: &[&str] = &["rcfile", "args", "enable", "reenable"];

/// The "shellcheck" mapping (`ShellcheckConfig`).
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct ShellcheckConfig {
    /// The shellcheckrc to read instead of `--norc`, relative to the root of the repository.
    pub rcfile: String,
    /// More arguments for shellcheck.
    pub args: Option<Vec<String>>,
    /// Optional checks to turn on (`--enable=`).
    pub enable: Option<Vec<String>>,
    /// Codes of [`SHELLCHECK_DEFAULT_EXCLUDES`] to report again.
    pub reenable: Option<Vec<String>>,
}

/// `shellcheckManagedOptions`: the options which jactionlint sets itself, with the reason.
fn managed_option(name: &str) -> Option<&'static str> {
    Some(match name {
        "-f" | "--format" | "-C" | "--color" => "jactionlint reads the JSON output",
        "-s" | "--shell" => "jactionlint passes the shell of each script",
        "--norc" => "use \"rcfile\" to read a shellcheckrc",
        "--rcfile" => "use \"rcfile\"",
        "-V" | "--version" | "-W" | "--wiki-link-count" => "the output would not be findings",
        _ => return None,
    })
}

impl ShellcheckConfig {
    pub(crate) fn decode(c: &mut Ctor, n: &Node, into: &mut ShellcheckConfig) {
        let Some(pairs) = c.mapping(n, "jactionlint.ShellcheckConfig") else { return };
        for (k, v) in pairs {
            let Some(key) = c.key(k) else { continue };
            match key.as_str() {
                "rcfile" => {
                    if let Some(s) = c.string(v, "string") {
                        into.rcfile = s;
                    }
                }
                "args" => into.args = c.strings(v),
                "enable" => into.enable = c.strings(v),
                "reenable" => into.reenable = c.strings(v),
                _ => {}
            }
        }
    }

    /// `validate`: the checks which need no file system.
    pub fn validate(&self) -> Result<(), String> {
        for a in self.args.iter().flatten() {
            if a == "-" || !a.starts_with('-') {
                return Err(format!(
                    "invalid argument {} in \"shellcheck.args\": write each option as one item with its value attached, \"--exclude=SC2129\" or \"-eSC2129\", and no file names: jactionlint passes the script itself",
                    go_quote(a)
                ));
            }
            let mut name = a.as_str();
            if let Some(i) = name.find('=') {
                name = &name[..i];
            }
            if !name.starts_with("--") && name.len() > 2 {
                // -fjson: the option letter with its value attached. Go cuts two bytes; when they end inside a
                // character, as in "-é", the name is no option
                name = name.get(..2).unwrap_or("");
            }
            if let Some(why) = managed_option(name) {
                return Err(format!("invalid argument {} in \"shellcheck.args\": {why}", go_quote(a)));
            }
        }
        for e in self.enable.iter().flatten() {
            let b = e.as_bytes();
            let ok = !b.is_empty()
                && b[0].is_ascii_lowercase()
                && b.iter().all(|c| c.is_ascii_lowercase() || c.is_ascii_digit() || *c == b'-');
            if !ok {
                return Err(format!(
                    "invalid check name {} in \"shellcheck.enable\": write the name of an optional check of shellcheck such as \"avoid-nullary-conditions\" or \"all\"",
                    go_quote(e)
                ));
            }
        }
        for code in self.reenable.iter().flatten() {
            if !SHELLCHECK_DEFAULT_EXCLUDES.contains(&code.as_str()) {
                return Err(format!(
                    "invalid code {} in \"shellcheck.reenable\": write one of the codes jactionlint excludes by default, {}. to exclude more codes, use \"--exclude=SC....\" in \"shellcheck.args\"",
                    go_quote(code),
                    SHELLCHECK_DEFAULT_EXCLUDES.join(", ")
                ));
            }
        }
        Ok(())
    }

    /// `extraArgs`: the arguments the configuration adds to the call of shellcheck.
    pub fn extra_args(&self) -> Vec<String> {
        let mut ret: Vec<String> = self.args.clone().unwrap_or_default();
        if let Some(e) = &self.enable
            && !e.is_empty()
        {
            ret.push(format!("--enable={}", e.join(",")));
        }
        ret
    }
}

/// `shellcheckRCFile`: the shellcheckrc to use for the files of a project. `flag` is the value of
/// `--shellcheck-rcfile` (relative to `cwd`); the value of the configuration is relative to `root`, the root of the
/// project. It returns an empty string when none is configured, and an error when the file does not exist or a
/// configuration of a repository points outside of it.
pub fn shellcheck_rc_file(flag: &str, cwd: &str, cfg: Option<&crate::Config>, root: &str) -> Result<String, String> {
    let (p, base, from) = if !flag.is_empty() {
        (flag.to_string(), cwd.to_string(), "--shellcheck-rcfile")
    } else if let Some(c) = cfg.filter(|c| !c.shellcheck.rcfile.is_empty()) {
        let base = if root.is_empty() { cwd } else { root };
        (c.shellcheck.rcfile.clone(), base.to_string(), "\"shellcheck.rcfile\"")
    } else {
        return Ok(String::new());
    };
    let p = if gopath::is_abs(&p) { p } else { gopath::join(&[&base, &p]) };
    if from != "--shellcheck-rcfile"
        && let Some(c) = cfg
        && !c.user_owned
        && !root.is_empty()
        && !gopath::is_path_in_dir(&gopath::abs(root), &gopath::abs(&p))
    {
        return Err(format!(
            "{from}: {} is outside of the repository. a config file of the repository can use only files inside it",
            go_quote(&c.shellcheck.rcfile)
        ));
    }
    match std::fs::metadata(&p) {
        Ok(m) if !m.is_dir() => Ok(gopath::abs(&p)),
        _ => Err(format!("{from}: the shellcheckrc {} does not exist or is not a file", go_quote(&p))),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn validate(arg: &str) -> Result<(), String> {
        ShellcheckConfig { args: Some(vec![arg.to_string()]), ..Default::default() }.validate()
    }

    #[test]
    fn option_names_which_are_not_ascii() {
        // v2 cuts the first two bytes: "-é" is no option, and "-fé" is -f with its value
        assert_eq!(validate("-é"), Ok(()));
        assert_eq!(validate("-é=x"), Ok(()));
        assert_eq!(
            validate("-fé"),
            Err("invalid argument \"-fé\" in \"shellcheck.args\": jactionlint reads the JSON output".to_string())
        );
    }
}
