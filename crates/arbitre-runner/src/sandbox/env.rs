//! The environment of a step (env.go).

use std::collections::{BTreeMap, BTreeSet};

/// `DefaultPassEnv`: the variables of the caller that a step still sees, the minimum for tools to find each other
/// and to print readable text. Everything else, secrets and tokens above all, is dropped.
pub const DEFAULT_PASS_ENV: &[&str] =
    &["PATH", "LANG", "LC_ALL", "LC_CTYPE", "LC_MESSAGES", "TERM", "TZ", "NO_COLOR", "COLORTERM"];

/// `dangerousEnv`: variables that change what code a process loads. A step can set them for itself in its own env,
/// but the runner refuses them from files that later steps read (GITHUB_ENV).
const DANGEROUS_ENV: &[&str] = &[
    "NODE_OPTIONS",
    "LD_PRELOAD",
    "LD_LIBRARY_PATH",
    "LD_AUDIT",
    "BASH_ENV",
    "ENV",
    "PYTHONSTARTUP",
    "PYTHONPATH",
    "RUBYOPT",
    "PERL5OPT",
    "GIT_SSH_COMMAND",
    "GIT_EXTERNAL_DIFF",
    "GIT_ASKPASS",
    "SSH_ASKPASS",
];

/// `IsDangerousEnv`: whether a variable must not be set through a file command such as GITHUB_ENV.
pub fn is_dangerous_env(name: &str) -> bool {
    // strings.ToUpper; the names that matter are ASCII
    let u = name.to_uppercase();
    DANGEROUS_ENV.contains(&u.as_str()) || u.starts_with("DYLD_") || u.starts_with("LD_")
}

/// `ScrubEnv`: the environment of a step. The variables of the parent that are listed in `pass`, then the extra
/// values, which win. `parent` and the result are in `KEY=VALUE` form; the result is sorted.
pub fn scrub_env<S: AsRef<str>>(parent: &[S], pass: &[&str], extra: &BTreeMap<String, String>) -> Vec<String> {
    let want: BTreeSet<&str> = pass.iter().copied().collect();
    let mut m: BTreeMap<String, String> = BTreeMap::new();
    for kv in parent {
        if let Some((k, v)) = kv.as_ref().split_once('=')
            && want.contains(k)
        {
            m.insert(k.to_string(), v.to_string());
        }
    }
    for (k, v) in extra {
        m.insert(k.clone(), v.clone());
    }
    let mut out: Vec<String> = m.into_iter().map(|(k, v)| format!("{k}={v}")).collect();
    // sort.Strings of KEY=VALUE, which is not the order of the keys when one key is a prefix of another
    out.sort();
    out
}
