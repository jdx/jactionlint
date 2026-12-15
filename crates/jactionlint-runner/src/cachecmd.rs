//! `jactionlint cache` (cachecmd.go): manages the local actions cache that `jactionlint run` uses.

use std::time::{Duration, SystemTime};

use crate::cache::Store;
use crate::cli::{EXIT_ERROR, EXIT_FAILURE, EXIT_OK, EXIT_USAGE, find_repo_root, out_write, parse_size};
use crate::contexts::{Inputs, read_repo_info};
use crate::engine::sanitize_name;
use crate::flags::FlagSet;
use crate::printer::Out;
use crate::util::{base, join2};

const CACHE_HELP: &str = "Usage: jactionlint cache COMMAND [OPTIONS]

Manage the local actions cache that 'jactionlint run' uses.

Commands:
  ls              list the entries of this repository's cache (--all: of every repository)
  rm KEY          remove the entries with this key (KEY* removes by prefix)
  prune           remove expired entries and apply the size limit
  path            print the directory of the cache

Options:
";

/// `CacheMain`: runs `jactionlint cache` and returns the exit status. args are the arguments after "cache".
pub fn main(args: &[String], stdout: Out, stderr: Out) -> i32 {
    let errf = |s: String| out_write(&stderr, &s);
    let (mut d, mut size, mut all, mut help) = (String::new(), String::new(), false, false);
    let (usages, rest) = {
        let mut fs = FlagSet::new();
        fs.string_p(&mut d, "cache-dir", "", "", "the cache directory (default ~/.cache/jactionlint/cache)");
        fs.string_p(&mut size, "cache-size", "", "", "size limit for prune, such as 2G (default 10G)");
        fs.bool_p(
            &mut all,
            "all",
            "",
            false,
            "with ls, rm and prune: every repository, not the one in the working directory",
        );
        fs.bool_p(&mut help, "help", "h", false, "print this help");
        if let Err(err) = fs.parse(args) {
            errf(format!("jactionlint cache: {err} (try jactionlint cache --help)\n"));
            return EXIT_USAGE;
        }
        (fs.usages(), fs.args().to_vec())
    };
    if help || rest.is_empty() {
        out_write(&stdout, CACHE_HELP);
        out_write(&stdout, &usages);
        return if help { EXIT_OK } else { EXIT_USAGE };
    }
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
    let cmd = rest[0].as_str();
    match cmd {
        "path" => {
            out_write(&stdout, &format!("{repo_dir}\n"));
            return EXIT_OK;
        }
        "ls" | "rm" | "prune" => {}
        _ => {
            errf(format!(
                "jactionlint cache: unknown command {} (ls, rm, prune, path)\n",
                jactionlint_core::gofmt::go_quote(cmd)
            ));
            return EXIT_USAGE;
        }
    }
    if cmd == "rm" && rest.len() != 2 {
        errf("jactionlint cache rm: give the key to remove\n".into());
        return EXIT_USAGE;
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
            "rm" => match st.remove(&rest[1]) {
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
