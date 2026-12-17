//! The `sarif` format: a SARIF 2.1.0 log (the SARIF part of format.go).

use std::cmp::Ordering;
use std::collections::{BTreeSet, HashMap};

use jactionlint_config::registry::{RuleInfo, lookup_rule};
use jactionlint_core::{Error, Fix, NoFix, NoFixCode, Severity, TextEdit};

use super::fingerprint::sarif_fingerprints;
use super::json::{Encoding, Json, Object, encode, sorted_map};
use super::source::{ColumnCursor, LineIndex};
use super::{FileResult, RunInfo, to_pascal_case};

/// The level of a SARIF result or rule.
fn sarif_level(s: Severity) -> &'static str {
    match s {
        Severity::Info => "note",
        Severity::Warn => "warning",
        _ => "error",
    }
}

/// `sarifURI`: the URI of a file path. A relative path stays relative, so that consumers resolve it from the
/// directory where jactionlint ran, which is how hk and GitHub find the file.
pub fn sarif_uri(path: &str) -> String {
    let p = if cfg!(windows) { path.replace('\\', "/") } else { path.to_string() };
    // `url.URL{Path: p}.String()`, with the scheme `file` for an absolute path
    let escaped = escape_path(&p);
    if std::path::Path::new(path).is_absolute() {
        let slash = if p.starts_with('/') { "" } else { "/" }; // a Windows drive letter
        return format!("file://{slash}{escaped}");
    }
    if p == "*" {
        return "*".to_string();
    }
    // A colon in the first segment would be read as a scheme: RFC 3986 says to start with a dot segment
    if escaped.split('/').next().is_some_and(|s| s.contains(':')) {
        return format!("./{escaped}");
    }
    escaped
}

/// `url.PathEscape` of a whole path (`escape(s, encodePath)` in net/url).
fn escape_path(p: &str) -> String {
    let mut s = String::new();
    for &b in p.as_bytes() {
        let keep = b.is_ascii_alphanumeric() || b"-_.~$&+,/:;=@".contains(&b);
        if keep {
            s.push(b as char);
        } else {
            s.push_str(&format!("%{b:02X}"));
        }
    }
    s
}

/// `editsConflict`: whether two edits cannot be applied together. Identical edits do not conflict, since tools
/// apply them once.
pub fn edits_conflict(a: &TextEdit, b: &TextEdit) -> bool {
    if a == b {
        return false;
    }
    let (a, b) = if a.start > b.start { (b, a) } else { (a, b) };
    b.start < a.end || (b.start == a.start && (a.end == a.start || b.end == b.start))
}

/// `editSet`: edits which do not conflict with each other, ordered by start and then by end, so that whether another
/// edit conflicts with one of them is found without looking at all of them. Edits which start at one offset are
/// identical or come from one fix: insertions there and at most one replacement, which is last as it ends furthest.
#[derive(Default)]
struct EditSet {
    sorted: Vec<TextEdit>,
}

impl EditSet {
    fn find(&self, start: usize) -> usize {
        self.sorted.partition_point(|e| e.start < start)
    }

    fn has(&self, e: &TextEdit) -> bool {
        self.sorted[self.find(e.start)..].iter().take_while(|s| s.start == e.start).any(|s| s == e)
    }

    fn conflicts(&self, e: &TextEdit) -> bool {
        if self.has(e) {
            return false;
        }
        let mut i = self.find(e.start);
        // The edits are disjoint, so only the one just before can reach into e: of the edits which start where it
        // does, the one which ends furthest (v2 inserts each edit first among them, so an insertion of a fix could
        // hide its replacement here)
        if i > 0 && edits_conflict(&self.sorted[i - 1], e) {
            return true;
        }
        // Every edit which starts inside e, or where e starts, conflicts (the identical edit is excluded above)
        while i < self.sorted.len() && self.sorted[i].start < e.end.max(e.start + 1) {
            if edits_conflict(&self.sorted[i], e) {
                return true;
            }
            i += 1;
        }
        false
    }

    fn add(&mut self, e: &TextEdit) {
        if !self.has(e) {
            let i = self.sorted.partition_point(|s| (s.start, s.end) <= (e.start, e.end));
            self.sorted.insert(i, e.clone());
        }
    }
}

fn region(start_line: usize, start_column: usize, end_line: usize, end_column: usize) -> Json {
    Object::new()
        .field("startLine", start_line)
        .field_unless(start_column == 0, "startColumn", start_column)
        .field_unless(end_line == 0, "endLine", end_line)
        .field_unless(end_column == 0, "endColumn", end_column)
        .build()
}

fn message(text: &str) -> Json {
    Object::new().field("text", text).build()
}

/// `sarifFixes`: the `fixes` of a result. None when the finding has no fix, when the fix is unsafe, or when its
/// edits are invalid or conflict with the edits which are already in the log, with the reason in the last cases.
/// Tools like `hk util sarif-diff` apply the fixes of all results together and give up when one of them is broken,
/// so a fix which could not be applied is better left out.
fn sarif_fixes(
    e: &Error,
    x: &LineIndex,
    cur: &mut ColumnCursor,
    accepted: &mut EditSet,
) -> (Option<Json>, Option<NoFix>) {
    let Some(f) = &e.fix else { return (None, None) };
    let no_fix = |code, reason: String| NoFix { code, reason, option: String::new() };
    if !f.valid_for(x.src) {
        return (None, Some(no_fix(NoFixCode::InvalidEdit, "a fix is attached but its edits do not fit the source (out of range, reversed, empty or overlapping), so it is not offered here".to_string())));
    }
    if f.unsafe_ {
        // The fix exists but code scanning must not offer it: say so instead of leaving the result looking like advice
        return (
            None,
            Some(no_fix(
                NoFixCode::UnsafeEdit,
                format!(
                    "a fix exists ({}) but it may change the behavior of the workflow, so it is not offered here: review it and apply it with --fix=unsafe",
                    f.description
                ),
            )),
        );
    }
    if f.edits.iter().any(|edit| accepted.conflicts(edit)) {
        return (
            None,
            Some(no_fix(
                NoFixCode::EditConflict,
                format!(
                    "a fix exists ({}) but its edit overlaps the fix of another finding in this log: apply that one, then run jactionlint again",
                    f.description
                ),
            )),
        );
    }

    let uri = sarif_uri(&e.filepath);
    let mut edits = f.edits.clone();
    edits.sort_by_key(|e| (e.start, e.end));
    let mut replacements = Vec::new();
    for edit in &edits {
        // The findings are in the order of the source, so the cursor reads a line once for all of its fixes
        let (sl, sc) = x.position_from(cur, edit.start);
        let (el, ec) = x.position_from(cur, edit.end);
        replacements.push(
            Object::new()
                .field("deletedRegion", region(sl, sc, el, ec))
                .field("insertedContent", Object::new().field("text", &edit.new_text).build())
                .build(),
        );
        accepted.add(edit);
    }
    let desc = if f.description.is_empty() { format!("Fix {}", e.id) } else { f.description.clone() };
    let change = Object::new()
        .field("artifactLocation", Object::new().field("uri", uri).build())
        .field("replacements", Json::Array(replacements))
        .build();
    let fix = Object::new().field("description", message(&desc)).field("artifactChanges", vec![change]).build();
    (Some(Json::Array(vec![fix])), None)
}

/// `compareErrorFixes`: the order of the fixes of findings which are the same otherwise. The unsafe fix comes first.
fn compare_fixes(l: Option<&Fix>, r: Option<&Fix>) -> Ordering {
    let (l, r) = match (l, r) {
        (None, None) => return Ordering::Equal,
        (None, _) => return Ordering::Greater,
        (_, None) => return Ordering::Less,
        (Some(l), Some(r)) => (l, r),
    };
    r.unsafe_
        .cmp(&l.unsafe_)
        .then_with(|| l.description.cmp(&r.description))
        .then(l.edits.len().cmp(&r.edits.len()))
        .then_with(|| {
            l.edits
                .iter()
                .zip(&r.edits)
                .map(|(a, b)| a.start.cmp(&b.start).then(a.end.cmp(&b.end)).then_with(|| a.new_text.cmp(&b.new_text)))
                .find(|o| o.is_ne())
                .unwrap_or(Ordering::Equal)
        })
}

/// `compareErrors`: by file, position, message and fix.
pub fn compare_errors(a: &Error, b: &Error) -> Ordering {
    jactionlint_core::error::compare(a, b).then_with(|| compare_fixes(a.fix.as_ref(), b.fix.as_ref()))
}

/// `sarifRuleProperties`: the tags (the group) and the profile which enables the rule: `online` for the rules of
/// `--online`, none when the configuration has to turn the rule on.
fn rule_properties(info: &RuleInfo) -> Json {
    let profile = if info.online { Some("online") } else { info.profile.map(|p| p.as_str()) };
    Object::new().field_opt("profile", profile).field("tags", vec![Json::from(info.group.as_str())]).build()
}

/// `semverRe`: whether the version starts with three numbers.
fn is_semver(v: &str) -> bool {
    let mut parts = v.splitn(3, '.');
    let digits = |s: &str| !s.is_empty() && s.bytes().all(|b| b.is_ascii_digit());
    let (Some(a), Some(b), Some(c)) = (parts.next(), parts.next(), parts.next()) else { return false };
    digits(a) && digits(b) && c.bytes().next().is_some_and(|b| b.is_ascii_digit())
}

/// `sarifPrinter.print`.
pub(super) fn print(results: &[FileResult], info: &RunInfo, hide_baselined: bool, version: &str) -> String {
    // Files are sorted so that the log does not depend on the order of the arguments
    let mut files: Vec<(&FileResult, Vec<Error>)> = results.iter().map(|r| (r, r.errs.clone())).collect();
    files.sort_by(|a, b| a.0.path.cmp(&b.0.path));
    for (r, errs) in &mut files {
        if r.baselined.is_empty() || hide_baselined {
            continue;
        }
        errs.extend(r.baselined.iter().cloned());
        errs.sort_by(compare_errors);
    }

    // Only the rules which appear in the results are described
    let ids: BTreeSet<&str> = files.iter().flat_map(|(_, errs)| errs.iter().map(|e| e.id.as_str())).collect();
    let mut index = HashMap::new();
    let mut rules = Vec::new();
    for id in ids {
        let Some(info) = lookup_rule(id) else { continue }; // a custom rule
        index.insert(id.to_string(), rules.len());
        rules.push(
            Object::new()
                .field("id", info.id)
                .field("name", to_pascal_case(info.id))
                .field("shortDescription", message(info.summary))
                .field("helpUri", info.doc_url())
                .field("defaultConfiguration", Object::new().field("level", sarif_level(info.default_level)).build())
                .field("properties", rule_properties(info))
                .build(),
        );
    }

    let mut artifacts: Vec<Json> = Vec::new();
    let mut artifact_index: HashMap<String, usize> = HashMap::new();
    let mut out = Vec::new();
    for (r, errs) in &files {
        let mut accepted = EditSet::default();
        let x = LineIndex::new(&r.src);
        let mut cur = ColumnCursor::default();
        let fingerprints = sarif_fingerprints(errs, &r.src);
        for (i, e) in errs.iter().enumerate() {
            let uri = sarif_uri(&e.filepath);
            let ai = *artifact_index.entry(uri.clone()).or_insert_with(|| {
                artifacts.push(
                    Object::new()
                        .field("location", Object::new().field("uri", &uri).build())
                        .field("sourceLanguage", "yaml")
                        .build(),
                );
                artifacts.len() - 1
            });

            let mut props: Vec<(&str, Json)> = Vec::new();
            if !e.kind.is_empty() && e.kind != e.id {
                props.push(("kind", e.kind.as_str().into()));
            }
            // --finding-context: so that results can be filtered by what triggers the workflow and by its token
            if !e.events.is_empty() {
                props.push(("events", Json::Array(e.events.iter().map(Json::from).collect())));
            }
            if !e.permissions.is_empty() {
                props.push(("permissions", sorted_map(e.permissions.iter().map(|(k, v)| (k.as_str(), v.as_str())))));
            }
            let (fixes, mut why) = sarif_fixes(e, &x, &mut cur, &mut accepted);
            if e.no_fix.is_some() && e.fix.is_none() {
                why = e.no_fix.clone();
            }
            if let Some(why) = why {
                // A result without fixes stays without them (hk's sarif-diff relies on it): the reason is a property
                props.push(("noFixCode", why.code.as_str().into()));
                props.push(("noFixReason", why.reason.into()));
                if !why.option.is_empty() {
                    props.push(("noFixOption", why.option.into()));
                }
            }

            let mut physical =
                Object::new().field("artifactLocation", Object::new().field("uri", &uri).field("index", ai).build());
            if e.line > 0 {
                let (mut el, mut ec, mut sc) = (0, 0, 0);
                if e.column > 0 {
                    sc = e.column;
                    if e.end_line >= e.line && e.end_column > 0 {
                        (el, ec) = (e.end_line, e.end_column);
                    }
                }
                physical = physical.field("region", region(e.line, sc, el, ec));
            }
            let location = Object::new().field("physicalLocation", physical.build()).build();
            let res = Object::new()
                .field("ruleId", &e.id)
                .field_opt("ruleIndex", index.get(&e.id).copied())
                .field("level", sarif_level(e.severity))
                .field("message", message(&e.message))
                .field("locations", vec![location])
                .field_opt("fixes", fixes)
                .field_unless(props.is_empty(), "properties", sorted_map(props))
                .field(
                    "partialFingerprints",
                    Object::new().field("jactionlint/contextHash/v1", &fingerprints[i]).build(),
                )
                .field_unless(
                    !e.baselined,
                    "suppressions",
                    vec![
                        Object::new()
                            .field("kind", "external")
                            .field("justification", "accepted by the jactionlint baseline")
                            .build(),
                    ],
                );
            out.push(res.build());
        }
    }

    let driver = Object::new()
        .field("name", "jactionlint")
        .field("version", version)
        .field_unless(!is_semver(version), "semanticVersion", version)
        .field("informationUri", "https://github.com/jdx/jactionlint")
        .field("rules", Json::Array(rules));
    let invocations = (!info.notes.is_empty()).then(|| {
        let notes = info
            .notes
            .iter()
            .map(|n| Object::new().field("level", "warning").field("message", message(n)).build())
            .collect::<Vec<_>>();
        vec![Object::new().field("executionSuccessful", true).field("toolConfigurationNotifications", notes).build()]
    });
    let mut props: Vec<(&str, Json)> = Vec::new();
    if let Some(c) = &info.changed {
        props.push(("changedSince", c.to_json()));
    }
    if let Some(o) = &info.online {
        props.push(("onlineCoverage", o.clone()));
    }
    if !info.tools.is_empty() {
        props.push(("externalTools", sorted_map(info.tools.iter().map(|(k, v)| (k.as_str(), v.to_json())))));
    }
    let has_props = info.online.is_some() || !info.tools.is_empty() || info.changed.is_some();
    let run = Object::new()
        .field("tool", Object::new().field("driver", driver.build()).build())
        .field_opt("invocations", invocations.map(Json::Array))
        .field_unless(artifacts.is_empty(), "artifacts", Json::Array(artifacts))
        .field("columnKind", "unicodeCodePoints")
        .field("results", Json::Array(out))
        .field_unless(!has_props, "properties", sorted_map(props))
        .build();
    let log = Object::new()
        .field("$schema", "https://json.schemastore.org/sarif-2.1.0.json")
        .field("version", "2.1.0")
        .field("runs", vec![run])
        .build();
    encode(&log, Encoding { escape_html: false, indent: true })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn uri() {
        // TestSARIFURI in format_test.go
        for (path, want) in [
            (".github/workflows/ci.yaml", ".github/workflows/ci.yaml"),
            ("dir with space/a b.yaml", "dir%20with%20space/a%20b.yaml"),
            ("<stdin>", "%3Cstdin%3E"),
            ("日本語.yaml", "%E6%97%A5%E6%9C%AC%E8%AA%9E.yaml"),
            ("a:b/c.yaml", "./a:b/c.yaml"),
        ] {
            assert_eq!(sarif_uri(path), want, "{path}");
        }
        if !cfg!(windows) {
            assert_eq!(sarif_uri("/abs/dir/a.yaml"), "file:///abs/dir/a.yaml");
        }
    }

    #[test]
    fn conflicts() {
        // TestEditsConflict in format_test.go
        let e = |s, e, t: &str| TextEdit { start: s, end: e, new_text: t.to_string() };
        for (i, (a, b, want)) in [
            (e(0, 2, "x"), e(2, 4, "y"), false),
            (e(0, 3, "x"), e(2, 4, "y"), true),
            (e(2, 4, "y"), e(0, 3, "x"), true),
            (e(1, 2, "x"), e(1, 2, "x"), false),
            (e(1, 1, "x"), e(1, 1, "y"), true),
            (e(1, 1, "x"), e(1, 3, "y"), true),
            (e(1, 3, "y"), e(1, 1, "x"), true),
            (e(1, 1, "x"), e(2, 3, "y"), false),
        ]
        .into_iter()
        .enumerate()
        {
            assert_eq!(edits_conflict(&a, &b), want, "case {i}");
        }
        let mut s = EditSet::default();
        s.add(&e(5, 8, "a"));
        assert!(s.conflicts(&e(7, 9, "b")));
        assert!(s.conflicts(&e(2, 6, "b")));
        assert!(!s.conflicts(&e(5, 8, "a")));
        assert!(!s.conflicts(&e(8, 9, "b")));

        // A fix which inserts and replaces at one offset: its replacement still conflicts with what starts inside it,
        // whichever order the edits are added in
        for edits in [[e(0, 0, "i"), e(0, 10, "r")], [e(0, 10, "r"), e(0, 0, "i")]] {
            let mut s = EditSet::default();
            for x in &edits {
                s.add(x);
            }
            assert!(s.conflicts(&e(2, 3, "b")), "{edits:?}");
            assert!(s.conflicts(&e(9, 9, "b")), "{edits:?}");
            assert!(!s.conflicts(&e(10, 11, "b")), "{edits:?}");
        }
    }

    #[test]
    fn many_fixes_on_a_line() {
        // The column of each end of each edit was counted from the start of the line, and the line normalized and
        // hashed for the fingerprint of each finding: 20,000 findings on an 80 KB line took 10 seconds
        let head = "on: push # ";
        let src = format!("{head}{}\n", "a\u{200b}".repeat(20000));
        let errs: Vec<Error> = (0..20000)
            .map(|k| {
                let start = head.len() + 4 * k + 1;
                let mut e = Error::new("invisible-characters", "invisible-characters", 1, head.len() + 2 * k + 2, "m");
                e.filepath = "a.yaml".to_string();
                e.fix = Some(Fix {
                    description: "d".to_string(),
                    unsafe_: false,
                    edits: vec![TextEdit { start, end: start + 3, new_text: String::new() }],
                });
                e
            })
            .collect();
        let results = [FileResult { path: "a.yaml".to_string(), src: src.into_bytes(), errs, ..Default::default() }];
        let start = std::time::Instant::now();
        let out = print(&results, &RunInfo::default(), false, "test");
        assert!(start.elapsed() < std::time::Duration::from_secs(3), "{:?}", start.elapsed());
        let out: String = out.split_whitespace().collect();
        let first = r#""deletedRegion":{"startLine":1,"startColumn":13,"endLine":1,"endColumn":14}"#;
        let last = r#""deletedRegion":{"startLine":1,"startColumn":40011,"endLine":1,"endColumn":40012}"#;
        assert!(out.contains(first) && out.contains(last));
        assert!(out.contains(":20000\""), "the fingerprints are numbered");
    }

    #[test]
    fn semver() {
        assert!(is_semver("3.0.0-alpha.0"));
        assert!(is_semver("1.2.3"));
        assert!(!is_semver("v1.2.3"));
        assert!(!is_semver("1.2"));
        assert!(!is_semver("unknown"));
    }
}
