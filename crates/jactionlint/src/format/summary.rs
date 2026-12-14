//! The port of format_summary.go: how many findings there are per rule and per file, the new ones and the ones the
//! baseline accepts apart. It is for CI logs and for planning the adoption of a stricter configuration: the findings
//! themselves are not printed.

use std::collections::HashMap;
use std::io::{self, Write};

use super::FileResult;

#[derive(Clone, Copy, Default)]
struct Count {
    fresh: usize,
    baselined: usize,
}

impl Count {
    fn total(self) -> usize {
        self.fresh + self.baselined
    }
}

/// `countNoun`: "1 finding", "2 findings", "2 baseline entries".
pub(crate) fn count_noun(n: usize, noun: &str) -> String {
    if n == 1 {
        format!("{n} {noun}")
    } else if let Some(stem) = noun.strip_suffix('y') {
        format!("{n} {stem}ies")
    } else {
        format!("{n} {noun}s")
    }
}

/// `%-*s` of Go: the text padded with spaces to the width, counted in code points.
fn pad_right(s: &str, width: usize) -> String {
    let n = s.chars().count();
    format!("{s}{}", " ".repeat(width.saturating_sub(n)))
}

pub(super) fn print(w: &mut dyn Write, results: &[FileResult]) -> io::Result<()> {
    let mut by_rule: HashMap<&str, Count> = HashMap::new();
    let mut by_file: HashMap<&str, Count> = HashMap::new();
    let mut total = Count::default();
    let (mut files, mut files_with_findings) = (0, 0);
    let (mut unused, mut baseline_seen) = (0, false);

    fn add<'a>(m: &mut HashMap<&'a str, Count>, key: &'a str, baselined: bool) {
        let c = m.entry(key).or_default();
        if baselined {
            c.baselined += 1;
        } else {
            c.fresh += 1;
        }
    }
    for r in results {
        if r.baseline_file {
            baseline_seen = true;
            unused += r.stale.len();
            continue;
        }
        files += 1;
        for e in &r.errs {
            add(&mut by_rule, &e.id, false);
            add(&mut by_file, &r.path, false);
            total.fresh += 1;
        }
        for e in &r.baselined {
            add(&mut by_rule, &e.id, true);
            add(&mut by_file, &r.path, true);
            total.baselined += 1;
        }
        if !r.errs.is_empty() || !r.baselined.is_empty() {
            files_with_findings += 1;
        }
    }
    let show_baseline = baseline_seen || total.baselined > 0;
    write!(w, "{} in {files_with_findings} of {files} files", count_noun(total.total(), "finding"))?;
    if show_baseline {
        write!(w, ": {} new, {} baselined", total.fresh, total.baselined)?;
    }
    writeln!(w)?;
    if baseline_seen {
        let verb = if unused == 1 { "matches" } else { "match" };
        writeln!(w, "{} {verb} nothing any more", count_noun(unused, "baseline entry"))?;
    }
    if total.total() == 0 {
        return Ok(());
    }

    let mut table = |title: &str, m: &HashMap<&str, Count>| -> io::Result<()> {
        let mut keys: Vec<&str> = m.keys().copied().collect();
        keys.sort_by(|a, b| m[b].total().cmp(&m[a].total()).then(a.cmp(b)));
        // The width is in bytes, as `len` in Go, while the padding counts code points
        let width = keys.iter().map(|k| k.len()).chain([title.len()]).max().unwrap_or(0);
        writeln!(w)?;
        if show_baseline {
            writeln!(w, "{}  {:>5}  {:>9}  {:>5}", pad_right(title, width), "new", "baselined", "total")?;
        } else {
            writeln!(w, "{}  {:>8}", pad_right(title, width), "findings")?;
        }
        for k in keys {
            let c = m[k];
            if show_baseline {
                writeln!(w, "{}  {:>5}  {:>9}  {:>5}", pad_right(k, width), c.fresh, c.baselined, c.total())?;
            } else {
                writeln!(w, "{}  {:>8}", pad_right(k, width), c.total())?;
            }
        }
        Ok(())
    };
    table("by rule", &by_rule)?;
    table("by file", &by_file)
}

#[cfg(test)]
mod tests {
    use super::*;
    use jactionlint_core::Error;

    fn e(id: &str) -> Error {
        Error::new("k", id, 1, 1, "m")
    }

    #[test]
    fn counts() {
        let results = vec![
            FileResult { path: "a.yaml".into(), errs: vec![e("x"), e("y"), e("x")], ..Default::default() },
            FileResult { path: "b.yaml".into(), ..Default::default() },
        ];
        let mut b = Vec::new();
        print(&mut b, &results).unwrap();
        let want = "3 findings in 1 of 2 files\n\nby rule  findings\nx               2\ny               1\n\nby file  findings\na.yaml          3\n";
        assert_eq!(String::from_utf8(b).unwrap(), want);

        let results = vec![
            FileResult { path: "a.yaml".into(), baselined: vec![e("x")], ..Default::default() },
            FileResult { baseline_file: true, stale: vec![e("unused-baseline-entry")], ..Default::default() },
        ];
        let mut b = Vec::new();
        print(&mut b, &results).unwrap();
        let want = "1 finding in 1 of 1 files: 0 new, 1 baselined\n1 baseline entry matches nothing any more\n\nby rule    new  baselined  total\nx            0          1      1\n\nby file    new  baselined  total\na.yaml       0          1      1\n";
        assert_eq!(String::from_utf8(b).unwrap(), want);
        assert_eq!(count_noun(0, "baseline entry"), "0 baseline entries");
    }
}
