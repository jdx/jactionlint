//! `jactionlint cache` (cachecmd.go): manages the local actions cache that `jactionlint run` uses.

use std::time::{Duration, SystemTime};

use crate::cache::Store;
use crate::cli::{EXIT_ERROR, EXIT_FAILURE, EXIT_OK, EXIT_USAGE, find_repo_root, out_write, parse_size};
use crate::contexts::{Inputs, read_repo_info};
use crate::engine::sanitize_name;
use crate::printer::Out;
use crate::util::{base, join2};

/// The options and the command of `jactionlint cache`.
#[derive(Debug, usage_rs::Args)]
#[usage(disable_help_subcommand)]
pub struct CacheArgs {
    /// the cache directory (default ~/.cache/jactionlint/cache)
    #[usage(long, global, value_name = "DIR", allow_hyphen_values, value_hint = usage_rs::ValueHint::DirPath)]
    pub cache_dir: Option<String>,
    /// size limit for prune, such as 2G (default 10G)
    #[usage(long, global, value_name = "SIZE", allow_hyphen_values)]
    pub cache_size: Option<String>,
    /// with ls, rm and prune: every repository, not the one in the working directory
    #[usage(long, global, bool_value)]
    pub all: bool,
    #[usage(subcommand)]
    pub command: CacheCommand,
}

/// The commands of `jactionlint cache`.
#[derive(Debug, usage_rs::Subcommands)]
pub enum CacheCommand {
    /// list the entries of this repository's cache (--all: of every repository)
    Ls,
    /// remove the entries with this key (KEY* removes by prefix)
    Rm(RmArgs),
    /// remove expired entries and apply the size limit
    Prune,
    /// print the directory of the cache
    Path,
}

/// The operand of `jactionlint cache rm`.
#[derive(Debug, usage_rs::Args)]
pub struct RmArgs {
    /// the key of the entries to remove; KEY* removes the entries whose key starts with KEY
    #[usage(arg, name = "KEY")]
    pub key: String,
}

/// `CacheMain`: runs `jactionlint cache` and returns the exit status.
pub fn main(args: CacheArgs, stdout: Out, stderr: Out) -> i32 {
    let errf = |s: String| out_write(&stderr, &s);
    let (d, size, all) = (args.cache_dir.unwrap_or_default(), args.cache_size.unwrap_or_default(), args.all);
    let (cmd, key) = match &args.command {
        CacheCommand::Ls => ("ls", ""),
        CacheCommand::Rm(rm) => ("rm", rm.key.as_str()),
        CacheCommand::Prune => ("prune", ""),
        CacheCommand::Path => ("path", ""),
    };
    let mut max_bytes = 0;
    if !size.is_empty() {
        match parse_size(&size) {
            Ok(n) => max_bytes = n,
            Err(e) => {
                errf(format!("jactionlint cache: --cache-size: {e}\n"));
                return EXIT_USAGE;
            }
        }
    }
    let cwd = match std::env::current_dir() {
        Ok(c) => c.to_string_lossy().into_owned(),
        Err(e) => {
            errf(format!("jactionlint cache: getwd: {}\n", crate::util::os_text(&e)));
            return EXIT_ERROR;
        }
    };
    let input = Inputs { repo: read_repo_info(&find_repo_root(&cwd)), ..Default::default() };
    let base_dir = if d.is_empty() {
        match crate::rundir::state_dir() {
            Ok(s) => join2(&s, "cache"),
            Err(e) => {
                errf(format!("jactionlint cache: {e}\n"));
                return EXIT_ERROR;
            }
        }
    } else {
        d.clone()
    };
    let repo_dir = join2(&base_dir, &sanitize_name(&format!("{}-{}", input.repo.owner, input.repo.name)));
    let mut dirs = vec![repo_dir.clone()];
    if all {
        dirs.clear();
        if let Ok(rd) = std::fs::read_dir(&base_dir) {
            let mut names: Vec<String> = rd
                .flatten()
                .filter(|e| e.file_type().is_ok_and(|t| t.is_dir()))
                .map(|e| e.file_name().to_string_lossy().into_owned())
                .collect();
            names.sort();
            dirs.extend(names.iter().map(|n| join2(&base_dir, n)));
        }
    }
    if cmd == "path" {
        out_write(&stdout, &format!("{repo_dir}\n"));
        return EXIT_OK;
    }
    let mut status = EXIT_OK;
    let mut total = 0;
    for d in &dirs {
        if std::fs::metadata(d).is_err() {
            continue;
        }
        let mut st = match Store::open(d) {
            Ok(s) => s,
            Err(e) => {
                errf(format!("jactionlint cache: {e}\n"));
                status = EXIT_ERROR;
                continue;
            }
        };
        if max_bytes > 0 {
            st.max_bytes = max_bytes;
        }
        match cmd {
            "ls" => {
                let es = match st.list() {
                    Ok(es) => es,
                    Err(e) => {
                        errf(format!("jactionlint cache: {e}\n"));
                        status = EXIT_ERROR;
                        continue;
                    }
                };
                if all && !es.is_empty() {
                    out_write(&stdout, &format!("{}\n", base(d)));
                }
                for e in &es {
                    let since = SystemTime::now().duration_since(e.last_used).unwrap_or(Duration::ZERO);
                    out_write(
                        &stdout,
                        &format!(
                            "{:>10}  {:<8}  {:<22}  {}\n",
                            human_size(e.size),
                            age(since),
                            e.scope.strip_prefix("refs/heads/").unwrap_or(&e.scope),
                            e.key
                        ),
                    );
                }
                total += es.len();
            }
            "rm" => match st.remove(key) {
                Ok(n) => total += n,
                Err(e) => {
                    errf(format!("jactionlint cache: {e}\n"));
                    status = EXIT_ERROR;
                }
            },
            _ => match st.prune() {
                Ok(n) => total += n,
                Err(e) => {
                    errf(format!("jactionlint cache: {e}\n"));
                    status = EXIT_ERROR;
                }
            },
        }
    }
    match cmd {
        "ls" => {
            if total == 0 {
                out_write(&stdout, &format!("the cache is empty ({repo_dir})\n"));
            }
        }
        "rm" => {
            out_write(&stdout, &format!("removed {total} entr{}\n", plural(total, "y", "ies")));
            if total == 0 {
                return EXIT_FAILURE;
            }
        }
        _ => out_write(&stdout, &format!("removed {total} file{}\n", plural(total, "", "s"))),
    }
    status
}

fn plural(n: usize, one: &'static str, many: &'static str) -> &'static str {
    if n == 1 { one } else { many }
}

/// `humanSize`.
fn human_size(n: i64) -> String {
    if n >= 1 << 30 {
        format!("{:.1} GiB", n as f64 / f64::from(1u32 << 30))
    } else if n >= 1 << 20 {
        format!("{:.1} MiB", n as f64 / f64::from(1u32 << 20))
    } else if n >= 1 << 10 {
        format!("{:.1} KiB", n as f64 / f64::from(1u32 << 10))
    } else {
        format!("{n} B")
    }
}

/// `age`.
fn age(d: Duration) -> String {
    let s = d.as_secs();
    if s < 60 {
        "now".to_string()
    } else if s < 3600 {
        format!("{}m ago", s / 60)
    } else if s < 48 * 3600 {
        format!("{}h ago", s / 3600)
    } else {
        format!("{}d ago", s / 86400)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn sizes_and_ages() {
        assert_eq!(human_size(512), "512 B");
        assert_eq!(human_size(1536), "1.5 KiB");
        assert_eq!(human_size(3 << 20), "3.0 MiB");
        assert_eq!(age(Duration::from_secs(30)), "now");
        assert_eq!(age(Duration::from_secs(600)), "10m ago");
        assert_eq!(age(Duration::from_secs(5 * 3600)), "5h ago");
        assert_eq!(age(Duration::from_secs(72 * 3600)), "3d ago");
    }
}
