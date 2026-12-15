//! `cargo xtask availability [[SRCFILE] DSTFILE]`, the port of scripts/generate-availability: writes
//! `availability_data.rs` of jactionlint-data, the contexts and special functions which each workflow key can use,
//! from the table "Context availability" of the contexts reference of github/docs. Without SRCFILE it fetches the
//! document; without DSTFILE, or with `-`, it writes to stdout.

use std::collections::BTreeMap;
use std::io::Write;
use std::path::Path;

use pulldown_cmark::{Event, HeadingLevel, Options, Parser, Tag, TagEnd};

use super::util;

const THE_URL: &str = "https://raw.githubusercontent.com/github/docs/refs/heads/main/content/actions/reference/workflows-and-actions/contexts.md";

/// The table in the repository.
pub const DEFAULT_OUTPUT: &str = "crates/jactionlint-data/src/availability_data.rs";

/// The rows of the table "Context availability": the cells of each row of its body, as text.
fn context_availability_table(src: &str) -> Option<Vec<Vec<String>>> {
    let mut depth = 0usize;
    let mut found_heading = false;
    // The text of the top-level heading of level 3 being read
    let mut heading: Option<String> = None;
    // The table being read, its current row and cell
    let mut table: Option<Vec<Vec<String>>> = None;
    let mut in_head = false;
    let mut row: Vec<String> = vec![];
    let mut cell: Option<String> = None;
    for ev in Parser::new_ext(src, Options::ENABLE_TABLES) {
        match ev {
            Event::Start(tag) => {
                if depth == 0 {
                    match tag {
                        Tag::Heading { level: HeadingLevel::H3, .. } => {
                            // The next level 3 heading ends the section of the table
                            if found_heading {
                                return None;
                            }
                            heading = Some(String::new());
                        }
                        Tag::Table(_) if found_heading => table = Some(vec![]),
                        _ => {}
                    }
                } else if table.is_some() {
                    match tag {
                        Tag::TableHead => in_head = true,
                        Tag::TableRow => row.clear(),
                        Tag::TableCell => cell = Some(String::new()),
                        _ => {}
                    }
                }
                depth += 1;
            }
            Event::End(end) => {
                depth -= 1;
                if depth == 0 {
                    if let Some(h) = heading.take()
                        && h == "Context availability"
                    {
                        found_heading = true;
                    }
                    if let Some(t) = table.take() {
                        return Some(t);
                    }
                } else if let Some(t) = table.as_mut() {
                    match end {
                        TagEnd::TableHead => in_head = false,
                        // The header row is not a row of the body
                        TagEnd::TableRow if !in_head => t.push(std::mem::take(&mut row)),
                        TagEnd::TableCell => row.push(cell.take().unwrap_or_default()),
                        _ => {}
                    }
                }
            }
            // `textOf` of goldmark: the text nodes, which code spans have too, and not raw HTML
            Event::Text(s) | Event::Code(s) => {
                if let Some(c) = cell.as_mut() {
                    c.push_str(&s);
                } else if let Some(h) = heading.as_mut() {
                    h.push_str(&s);
                }
            }
            _ => {}
        }
    }
    None
}

/// `split`: the comma-separated names of a cell, in lower case and sorted.
fn split(text: &str) -> Vec<String> {
    let text = text.trim();
    if text.is_empty() {
        return vec![];
    }
    util::sorted(text.split(',').map(|s| s.trim().to_lowercase()))
}

/// `html.UnescapeString` for the references which the document can have: the numeric ones and the named ones of
/// XML and `&nbsp;`.
fn unescape(s: &str) -> String {
    let mut out = String::with_capacity(s.len());
    let mut rest = s;
    while let Some(i) = rest.find('&') {
        out.push_str(&rest[..i]);
        rest = &rest[i..];
        let decoded = rest.find(';').and_then(|j| {
            let name = &rest[1..j];
            let c = match name {
                "lt" => Some('<'),
                "gt" => Some('>'),
                "amp" => Some('&'),
                "quot" => Some('"'),
                "apos" => Some('\''),
                "nbsp" => Some('\u{a0}'),
                n if n.starts_with("#x") || n.starts_with("#X") => {
                    u32::from_str_radix(&n[2..], 16).ok().and_then(char::from_u32)
                }
                n if n.starts_with('#') => n[1..].parse::<u32>().ok().and_then(char::from_u32),
                _ => None,
            };
            c.map(|c| (c, j + 1))
        });
        match decoded {
            Some((c, len)) => {
                out.push(c);
                rest = &rest[len..];
            }
            None => {
                out.push('&');
                rest = &rest[1..];
            }
        }
    }
    out.push_str(rest);
    out
}

/// `stripAndUnescape`: removes the template directives of the docs (`{% ... %}`) and the HTML escapes.
pub fn strip_and_unescape(s: &str) -> Result<String, String> {
    if s.contains("{% else %}") {
        return Err(format!("cannot strip template directives since it contains {{% else %}}: {s}"));
    }
    let re = regex::Regex::new(r"\{%[^%]+%\}").expect("the pattern is valid");
    Ok(unescape(&re.replace_all(s, "")))
}

/// The tables of the document.
#[derive(Debug, Default, PartialEq)]
pub struct Availability {
    /// The contexts and special functions of each workflow key, sorted by key
    pub keys: BTreeMap<String, (Vec<String>, Vec<String>)>,
    /// `SpecialFunctionNames`: the workflow keys of each special function, in the order of the table
    pub funcs: BTreeMap<String, Vec<String>>,
    /// `AllContexts`: the workflow keys of each context, sorted
    pub ctxs: BTreeMap<String, Vec<String>>,
    /// `allWorkflowKeys`: the keys of the table, sorted
    pub all_keys: Vec<String>,
}

impl Availability {
    fn add(&mut self, key: &str, ctx: Vec<String>, sp: Vec<String>) -> Result<(), String> {
        for s in &sp {
            self.funcs.entry(s.clone()).or_default().push(key.to_string());
        }
        for c in &ctx {
            self.ctxs.entry(c.clone()).or_default().push(key.to_string());
        }
        // v2 wrote a `switch` with a case per key, which does not compile with a key twice
        if self.keys.insert(key.to_string(), (util::sorted(ctx), util::sorted(sp))).is_some() {
            return Err(format!("the workflow key {key:?} is twice in the table"));
        }
        Ok(())
    }
}

/// `generate`: reads the table of the document.
pub fn parse(src: &str) -> Result<Availability, String> {
    let rows = context_availability_table(src).ok_or("no \"Context availability\" table was found")?;
    let mut a = Availability::default();
    for cs in rows {
        if cs.len() != 3 {
            return Err(format!("expected 3 rows in table but got [{}]", cs.join(" ")));
        }
        if cs[0] == "{% else %}" {
            break;
        }
        let cs = cs.iter().map(|c| strip_and_unescape(c)).collect::<Result<Vec<_>, _>>()?;
        let key = &cs[0];
        if key.is_empty() {
            continue;
        }
        let ctx = split(&cs[1]);
        let mut sp = split(&cs[2]);
        // 'None' means no special function is available. It was added by this commit:
        // https://github.com/github/docs/commit/ed18f98d128a2720d9a285b1ed48b161e4b9b7ef
        if sp.len() == 1 && sp[0] == "none" {
            sp.clear();
        }
        a.all_keys.push(key.clone());
        a.add(key, ctx, sp)?;
    }

    // XXX: `jobs.<job_id>.snapshot.if` is missing in contexts available table.
    // https://github.com/github/docs/issues/41255
    let snapshot_if = "jobs.<job_id>.snapshot.if";
    if !a.keys.contains_key(snapshot_if) {
        // The runner accepts the contexts, the status functions and hashFiles of a step condition since v2.335.0.
        // https://github.com/actions/runner/pull/4443
        // https://github.com/actions/runner/blob/main/src/Sdk/WorkflowParser/workflow-v1.0.json (snapshot-if)
        let ctx = ["github", "vars", "inputs", "needs", "strategy", "matrix", "steps", "job", "runner", "env"];
        let sp = ["always", "cancelled", "failure", "hashfiles", "success"];
        a.add(snapshot_if, ctx.map(String::from).to_vec(), sp.map(String::from).to_vec())?;
    }
    for ks in a.ctxs.values_mut() {
        ks.sort();
    }
    a.all_keys.sort();
    Ok(a)
}

/// The Rust table (`availability_data.rs`).
pub fn render(a: &Availability) -> String {
    let mut b = util::header("availability", "the contexts reference of github/docs");
    b.push_str("/// `WorkflowKeyAvailability` as a table: the workflow key, the contexts and the special functions available\n");
    b.push_str("/// there. Sorted by key.\n");
    b.push_str("pub(crate) static WORKFLOW_KEY_AVAILABILITY: &[(&str, &[&str], &[&str])] = &[\n");
    for (k, (ctx, sp)) in &a.keys {
        b.push_str(&format!("    ({}, {}, {}),\n", util::rust_quote(k), util::rust_strs(ctx), util::rust_strs(sp)));
    }
    b.push_str("];\n\n/// `SpecialFunctionNames`, sorted by name.\npub(crate) static SPECIAL_FUNCTION_NAMES: &[(&str, &[&str])] = &[\n");
    for (n, ks) in &a.funcs {
        b.push_str(&format!("    ({}, {}),\n", util::rust_quote(n), util::rust_strs(ks)));
    }
    b.push_str("];\n\n/// `AllContexts`, sorted by name.\npub(crate) static ALL_CONTEXTS: &[(&str, &[&str])] = &[\n");
    for (n, ks) in &a.ctxs {
        b.push_str(&format!("    ({}, {}),\n", util::rust_quote(n), util::rust_strs(ks)));
    }
    b.push_str("];\n\n/// `allWorkflowKeys`, the workflow keys of the documentation.\n");
    b.push_str(&format!("pub(crate) static ALL_WORKFLOW_KEYS: &[&str] = {};\n", util::rust_strs(&a.all_keys)));
    b
}

pub fn generate(src: &[u8]) -> Result<String, String> {
    Ok(render(&parse(&String::from_utf8_lossy(src))?))
}

/// `run`: the command line of the tool.
pub fn run(args: &[String], stdout: &mut dyn Write, url: &str) -> Result<(), String> {
    if args.len() > 2 {
        return Err("usage: cargo xtask availability [[srcfile] dstfile]".into());
    }
    let src = if args.len() == 2 {
        std::fs::read(&args[0]).map_err(|e| format!("could not read {}: {e}", args[0]))?
    } else {
        util::fetch(url)?
    };
    let out = generate(&src)?;
    match args.last() {
        Some(d) if d != "-" => util::write_file(Path::new(d), out.as_bytes()),
        _ => stdout.write_all(out.as_bytes()).map_err(|e| format!("could not write output: {e}")),
    }
}

pub fn main(args: &[String]) -> crate::Result {
    Ok(run(args, &mut std::io::stdout(), THE_URL)?)
}

/// Writes the table to its file in the repository, as `go generate` did in v2.
pub fn generate_default() -> crate::Result {
    let out = generate(&util::fetch(THE_URL)?)?;
    Ok(util::write_file(&util::repo_root().join(DEFAULT_OUTPUT), out.as_bytes())?)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn testdata(name: &str) -> String {
        util::repo_root().join("scripts/generate-availability/testdata").join(name).to_string_lossy().into_owned()
    }

    fn want() -> String {
        std::fs::read_to_string(testdata("ok.rs")).unwrap().replace("\r\n", "\n")
    }

    #[test]
    fn ok_write_stdout() {
        let mut out = vec![];
        run(&[testdata("ok.md"), "-".into()], &mut out, "").unwrap();
        assert_eq!(String::from_utf8(out).unwrap(), want());
    }

    #[test]
    fn ok_write_file() {
        let dir = std::env::temp_dir().join(format!("xtask-availability-{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        let dst = dir.join("availability_data.rs");
        let mut out = vec![];
        run(&[testdata("ok.md"), dst.to_string_lossy().into_owned()], &mut out, "").unwrap();
        assert!(out.is_empty());
        assert_eq!(std::fs::read_to_string(&dst).unwrap(), want());
        std::fs::remove_dir_all(&dir).unwrap();
    }

    #[test]
    fn error_generate() {
        for (file, want) in [
            ("no_heading.md", "no \"Context availability\" table was found"),
            ("no_table.md", "no \"Context availability\" table was found"),
            ("broken_table.md", "expected 3 rows in table but got"),
            ("else_directive.md", "cannot strip template directives since it contains {% else %}"),
        ] {
            let e = run(&[testdata(file), "-".into()], &mut vec![], "").unwrap_err();
            assert!(e.contains(want), "{file}: wanted {want:?} in {e:?}");
        }
    }

    #[test]
    fn strip_and_unescape_cases() {
        for (input, want) in [
            ("", ""),
            ("foo, bar", "foo, bar"),
            ("&lt;hello&gt;", "<hello>"),
            ("aaa{% ifhoge ... %}, foo, bar{% endif %}, bbb", "aaa, foo, bar, bbb"),
            ("&#60;&#x3e;&amp;&unknown;&", "<>&&unknown;&"),
        ] {
            assert_eq!(strip_and_unescape(input).unwrap(), want, "{input:?}");
        }
    }

    #[test]
    fn cmd_error() {
        let e = run(&["foo".into(), "bar".into(), "piyo".into()], &mut vec![], "").unwrap_err();
        assert!(e.contains("usage:"), "{e}");
        let e = run(&["oops-this-file-does-not-exist.md".into(), "-".into()], &mut vec![], "").unwrap_err();
        assert!(e.contains("oops-this-file-does-not-exist.md"), "{e}");
        let dst = Path::new("dir").join("does").join("not").join("exist").join("out.rs");
        let e = run(&[testdata("ok.md"), dst.to_string_lossy().into_owned()], &mut vec![], "").unwrap_err();
        assert!(e.contains(&*dst.to_string_lossy()), "{e}");
    }

    #[test]
    fn fetch_error() {
        let e = run(&[], &mut vec![], "foo://bar").unwrap_err();
        assert!(e.contains("could not fetch"), "{e}");
    }
}
