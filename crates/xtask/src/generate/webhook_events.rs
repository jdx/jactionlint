//! `cargo xtask webhook-events [[SRCFILE] DSTFILE]`, the port of scripts/generate-webhook-events: writes
//! `webhooks_data.rs` of jactionlint-data, the webhook events and their activity types, from the page of the events
//! that trigger workflows on docs.github.com. Without SRCFILE it fetches the page; without DSTFILE, or with `-`, it
//! writes to stdout.

use std::collections::BTreeMap;
use std::io::Write;
use std::path::Path;

use scraper::{ElementRef, Html, Node};

use super::util;

const THE_URL: &str =
    "https://docs.github.com/en/actions/reference/workflows-and-actions/events-that-trigger-workflows";

/// The table in the repository.
pub const DEFAULT_OUTPUT: &str = "crates/jactionlint-data/src/webhooks_data.rs";

/// Activity types which the documentation does not list but jactionlint must accept (`extraTypes`). They are added
/// to the types scraped from the documentation, so that regenerating the table does not drop them. An event of this
/// table which is missing in the documentation is an error, because it means the entry is stale.
///
/// Add an entry only with a source that shows that GitHub accepts the type. The sources are the schema of the
/// language service, https://github.com/actions/languageservices (workflow-parser/src/workflow-v1.0.json), and the
/// one of the runner, https://github.com/actions/runner (src/Sdk/WorkflowParser/workflow-v1.0.json).
pub const EXTRA_TYPES: &[(&str, &[&str])] = &[
    // There is no entry for merge_group: GitHub documents "destroyed" for the webhook event, but the page of the
    // workflow triggers and the workflow schemas of the runner and of the language service list only
    // "checks_requested" for on.merge_group.types (23f9662c had added it from the webhook documentation).
    // https://github.com/actions/languageservices/pull/384 ("The `stacked` activity type is now available on
    // `pull_request` and `pull_request_target` events for Actions.")
    ("pull_request", &["stacked"]),
    ("pull_request_target", &["stacked"]),
    // `image-version-activity-type` of the schema allows created, ready and deleted. The documentation says
    // "Not applicable" for the activity types of the event.
    ("image_version", &["created", "ready", "deleted"]),
];

/// The activity types of each event; `None` when they are custom (repository_dispatch).
pub type Parsed = BTreeMap<String, Option<Vec<String>>>;

/// `applyExtraTypes`: adds the activity types of `extra` which are not in `parsed` yet.
pub fn apply_extra_types(parsed: &mut Parsed, extra: &[(&str, &[&str])]) -> Result<(), String> {
    for (event, types) in extra {
        let Some(have) = parsed.get_mut(*event) else {
            return Err(format!("event {event:?} of the extra activity types was not found in the document"));
        };
        let have = have.get_or_insert_with(Vec::new);
        for t in *types {
            if !have.iter().any(|h| h == t) {
                have.push(t.to_string());
            }
        }
    }
    Ok(())
}

fn attr<'a>(e: ElementRef<'a>, name: &str) -> &'a str {
    e.value().attr(name).unwrap_or("")
}

fn has_class(e: ElementRef, want: &str) -> bool {
    attr(e, "class").split_ascii_whitespace().any(|c| c == want)
}

/// `findNode`: the first element in pre-order, the root included, which matches.
fn find<'a>(root: ElementRef<'a>, pred: &dyn Fn(ElementRef) -> bool) -> Option<ElementRef<'a>> {
    root.descendants().filter_map(ElementRef::wrap).find(|e| pred(*e))
}

/// `text`: the text of every text node in the element, trimmed.
fn text(e: ElementRef) -> String {
    let s: String = e
        .descendants()
        .filter_map(|n| match n.value() {
            Node::Text(t) => Some(&**t),
            _ => None,
        })
        .collect();
    s.trim().to_string()
}

fn children<'a>(e: ElementRef<'a>, tag: &str) -> Vec<ElementRef<'a>> {
    e.children().filter_map(ElementRef::wrap).filter(|c| c.value().name() == tag).collect()
}

fn first_child<'a>(e: ElementRef<'a>, tag: &str) -> Option<ElementRef<'a>> {
    children(e, tag).into_iter().next()
}

/// `code`: the texts of the `code` elements in the element which are not empty.
fn code(e: ElementRef) -> Vec<String> {
    e.descendants()
        .filter_map(ElementRef::wrap)
        .filter(|c| c.value().name() == "code")
        .map(text)
        .filter(|t| !t.is_empty())
        .collect()
}

fn parse_table(hook: &str, table: ElementRef) -> Result<Option<Vec<String>>, String> {
    let label = attr(table, "aria-labelledby");
    if label != hook {
        return Err(format!("expected table[aria-labelledby] to be {hook:?}, got {label:?}"));
    }
    let thead = first_child(table, "thead").ok_or("missing thead element")?;
    let tr = first_child(thead, "tr").ok_or("missing header row in thead")?;
    let headers = children(tr, "th");
    if headers.len() < 2 {
        return Err(format!("expected at least 2 header columns, got {}", headers.len()));
    }
    let (h0, h1) = (text(headers[0]), text(headers[1]));
    if h0 != "Webhook event payload" {
        return Err(format!("expected first header to be \"Webhook event payload\", got {h0:?}"));
    }
    if h1 != "Activity types" {
        return Err(format!("expected second header to be \"Activity types\", got {h1:?}"));
    }
    let tbody = first_child(table, "tbody").ok_or("missing tbody element")?;
    let row = first_child(tbody, "tr").ok_or("missing first data row in tbody")?;
    let cells = children(row, "td");
    if cells.len() < 2 {
        return Err(format!("expected at least 2 data columns, got {}", cells.len()));
    }
    let types = code(cells[1]);
    if !types.is_empty() {
        return Ok(Some(types));
    }
    let t = text(cells[1]);
    if t.is_empty() || t.eq_ignore_ascii_case("Not applicable") {
        return Ok(Some(vec![]));
    }
    if t.eq_ignore_ascii_case("Custom") {
        return Ok(None);
    }
    Err(format!("unexpected activity types cell text {t:?}; expected code elements, \"Not applicable\", or \"Custom\""))
}

/// `parse`: the activity types of each webhook event, from the HTML of the page.
pub fn parse(src: &[u8]) -> Result<Parsed, String> {
    let doc = Html::parse_document(&String::from_utf8_lossy(src));
    let root = doc.root_element();
    let body = find(root, &|e| e.value().name() == "div" && attr(e, "data-search") == "article-body")
        .ok_or("article body was not found in HTML")?;
    let markdown = find(body, &|e| e.value().name() == "div" && has_class(e, "markdown-body"))
        .ok_or("markdown body was not found in HTML")?;

    let mut parsed = Parsed::new();
    let mut saw_about = false;
    let mut current = String::new();
    for n in markdown.children().filter_map(ElementRef::wrap) {
        let name = n.value().name();
        if name == "h2" {
            let id = attr(n, "id");
            if id == "about-events-that-trigger-workflows" {
                saw_about = true;
                current.clear();
                continue;
            }
            if !saw_about {
                continue;
            }
            // eventNameOfHeading
            current = if id.is_empty() { text(n) } else { id.to_string() };
            continue;
        }
        if !saw_about || current.is_empty() || name != "table" {
            continue;
        }
        let types = parse_table(&current, n)
            .map_err(|e| format!("could not parse webhook types table for {current:?}: {e}"))?;
        parsed.insert(std::mem::take(&mut current), types);
    }
    if !saw_about {
        return Err("\"About events that trigger workflows\" heading was missing".into());
    }
    if parsed.is_empty() {
        return Err("no webhook table was found in given HTML source".into());
    }
    Ok(parsed)
}

/// The Rust table (`webhooks_data.rs`), sorted by name; the types are in the order of the documentation.
pub fn render(parsed: &Parsed, from: &str) -> String {
    let mut b = util::header("webhook-events", from);
    b.push_str("use crate::webhooks::Webhook;\n\n");
    b.push_str(
        "/// `AllWebhookTypes`, sorted by name. The types are in the order of v2, which is the one of the documentation.\n",
    );
    b.push_str("pub(crate) static ALL_WEBHOOKS: &[Webhook] = &[\n");
    for (name, types) in parsed {
        let types = match types {
            None => "None".to_string(),
            Some(ts) => format!("Some({})", util::rust_strs(ts)),
        };
        b.push_str(&format!("    Webhook {{ name: {}, types: {types} }},\n", util::rust_quote(name)));
    }
    b.push_str("];\n");
    b
}

/// The table of an input: everything which can fail because of the input happens before an output is touched.
pub fn generate(src: &[u8], extra: &[(&str, &[&str])]) -> Result<String, String> {
    let mut p = parse(src)?;
    apply_extra_types(&mut p, extra)?;
    Ok(render(&p, THE_URL))
}

/// `run`: the command line of the tool.
pub fn run(args: &[String], stdout: &mut dyn Write, url: &str) -> Result<(), String> {
    if args.len() > 2 {
        return Err("usage: cargo xtask webhook-events [[srcfile] dstfile]".into());
    }
    let src = if args.len() == 2 {
        std::fs::read(&args[0]).map_err(|e| format!("could not read {}: {e}", args[0]))?
    } else {
        util::fetch(url)?
    };
    let out = generate(&src, EXTRA_TYPES)?;
    match args.last() {
        None => write_stdout(stdout, &out),
        Some(d) if d == "-" => write_stdout(stdout, &out),
        Some(d) => util::write_file(Path::new(d), out.as_bytes()),
    }
}

fn write_stdout(w: &mut dyn Write, s: &str) -> Result<(), String> {
    w.write_all(s.as_bytes()).map_err(|e| format!("could not write output: {e}"))
}

pub fn main(args: &[String]) -> crate::Result {
    Ok(run(args, &mut std::io::stdout(), THE_URL)?)
}

/// Writes the table to its file in the repository, as `go generate` did in v2.
pub fn generate_default() -> crate::Result {
    let dst = util::repo_root().join(DEFAULT_OUTPUT);
    let src = util::fetch(THE_URL)?;
    let out = generate(&src, EXTRA_TYPES)?;
    Ok(util::write_file(&dst, out.as_bytes())?)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn testdata(name: &str) -> String {
        util::repo_root().join("scripts/generate-webhook-events/testdata").join(name).to_string_lossy().into_owned()
    }

    fn run_to_string(args: &[String]) -> Result<String, String> {
        let mut out = vec![];
        run(args, &mut out, "")?;
        Ok(String::from_utf8(out).unwrap())
    }

    #[test]
    fn write_stdout_ok() {
        let have = run_to_string(&[testdata("ok.html"), "-".into()]).unwrap();
        let want = std::fs::read_to_string(testdata("ok.rs")).unwrap().replace("\r\n", "\n");
        assert_eq!(have, want);
    }

    #[test]
    fn write_file_ok() {
        let dir = std::env::temp_dir().join(format!("xtask-webhooks-{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        let dst = dir.join("webhooks_data.rs");
        std::fs::write(&dst, "old").unwrap();
        run(&[testdata("ok.html"), dst.to_string_lossy().into_owned()], &mut vec![], "").unwrap();
        let want = std::fs::read_to_string(testdata("ok.rs")).unwrap().replace("\r\n", "\n");
        assert_eq!(std::fs::read_to_string(&dst).unwrap(), want);
        std::fs::remove_dir_all(&dir).unwrap();
    }

    struct ErrWriter;
    impl Write for ErrWriter {
        fn write(&mut self, _: &[u8]) -> std::io::Result<usize> {
            Err(std::io::Error::other("dummy write error"))
        }
        fn flush(&mut self) -> std::io::Result<()> {
            Ok(())
        }
    }

    #[test]
    fn write_error() {
        let e = run(&[testdata("ok.html"), "-".into()], &mut ErrWriter, "").unwrap_err();
        assert!(e.contains("could not write output") && e.contains("dummy write error"), "{e}");
    }

    #[test]
    fn invalid_command_args() {
        let e = run(&["a".into(), "b".into(), "c".into()], &mut vec![], "").unwrap_err();
        assert!(e.contains("usage: cargo xtask webhook-events [[srcfile] dstfile]"), "{e}");
    }

    #[test]
    fn parse_error() {
        for (file, want) in [
            ("no_article_body.html", "article body was not found"),
            ("no_markdown_body.html", "markdown body was not found"),
            ("no_heading.html", r#""About events that trigger workflows" heading was missing"#),
            ("no_tables.html", "no webhook table was found"),
            (
                "mismatched_aria_labelledby.html",
                r#"could not parse webhook types table for "check_run": expected table[aria-labelledby] to be "check_run", got "check_suite""#,
            ),
            ("no_thead.html", r#"could not parse webhook types table for "check_run": missing thead element"#),
            (
                "no_header_row.html",
                r#"could not parse webhook types table for "check_run": missing header row in thead"#,
            ),
            (
                "too_few_headers.html",
                r#"could not parse webhook types table for "check_run": expected at least 2 header columns, got 1"#,
            ),
            (
                "non_webhook_table.html",
                r#"could not parse webhook types table for "check_run": expected first header to be "Webhook event payload", got "Operator""#,
            ),
            (
                "bad_second_header.html",
                r#"could not parse webhook types table for "check_run": expected second header to be "Activity types", got "Description""#,
            ),
            ("no_tbody.html", r#"could not parse webhook types table for "check_run": missing tbody element"#),
            (
                "no_table_row.html",
                r#"could not parse webhook types table for "check_run": missing first data row in tbody"#,
            ),
            (
                "too_few_columns.html",
                r#"could not parse webhook types table for "check_run": expected at least 2 data columns, got 1"#,
            ),
            (
                "bad_activity_types.html",
                r#"could not parse webhook types table for "check_run": unexpected activity types cell text "Surprise"; expected code elements, "Not applicable", or "Custom""#,
            ),
        ] {
            let e = run_to_string(&[testdata(file), "-".into()]).unwrap_err();
            assert!(e.contains(want), "{file}: wanted {want:?} in {e:?}");
        }
    }

    fn parsed(entries: &[(&str, &[&str])]) -> Parsed {
        entries.iter().map(|(k, v)| (k.to_string(), Some(v.iter().map(|s| s.to_string()).collect()))).collect()
    }

    /// The production table makes a types table generated from documentation which does not list the types accept
    /// them.
    #[test]
    fn production_extra_types() {
        let mut p = parsed(&[
            ("merge_group", &["checks_requested"]),
            ("pull_request", &["opened"]),
            ("pull_request_target", &["opened"]),
            ("image_version", &[]),
        ]);
        apply_extra_types(&mut p, EXTRA_TYPES).unwrap();
        for ev in ["pull_request", "pull_request_target"] {
            assert!(p[ev].as_ref().unwrap().iter().any(|t| t == "stacked"), "{ev}");
        }
        assert_eq!(p["image_version"], Some(vec!["created".into(), "ready".into(), "deleted".into()]));
    }

    const TEST_EXTRA: &[(&str, &[&str])] = &[("merge_group", &["destroyed"])];

    #[test]
    fn extra_types() {
        // added once
        let mut p = parsed(&[("merge_group", &["checks_requested"])]);
        apply_extra_types(&mut p, TEST_EXTRA).unwrap();
        apply_extra_types(&mut p, TEST_EXTRA).unwrap();
        assert_eq!(p["merge_group"], Some(vec!["checks_requested".into(), "destroyed".into()]));
        // already documented
        let mut p = parsed(&[("merge_group", &["destroyed", "checks_requested"])]);
        apply_extra_types(&mut p, TEST_EXTRA).unwrap();
        assert_eq!(p["merge_group"], Some(vec!["destroyed".into(), "checks_requested".into()]));
        // event missing in the document
        let e = apply_extra_types(&mut parsed(&[("fork", &[])]), TEST_EXTRA).unwrap_err();
        assert!(e.contains("event \"merge_group\""), "{e}");
    }

    #[test]
    fn existing_output_survives_error() {
        let ok = std::fs::read_to_string(testdata("ok.html")).unwrap();
        let no_merge_group = ok.replace("merge_group", "merge_groups");
        // merge_group is missing in the document, which is an error of the extra activity types
        assert!(generate(no_merge_group.as_bytes(), TEST_EXTRA).is_err());
        let dir = std::env::temp_dir().join(format!("xtask-webhooks-err-{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        let dst = dir.join("webhooks_data.rs");
        let existing = "// existing output\n";
        std::fs::write(&dst, existing).unwrap();
        assert!(run(&[testdata("no_tables.html"), dst.to_string_lossy().into_owned()], &mut vec![], "").is_err());
        assert_eq!(std::fs::read_to_string(&dst).unwrap(), existing);
        assert_eq!(std::fs::read_dir(&dir).unwrap().count(), 1, "a temporary file was left");
        std::fs::remove_dir_all(&dir).unwrap();
    }
}
