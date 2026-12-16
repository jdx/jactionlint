//! zizmor ignore comments (zizmor_ignore.go and zizmor_scope.go): `# zizmor: ignore[audit,...]` suppresses the
//! findings of jactionlint which the audits stand for, in the regions where zizmor would apply the comment, and
//! `jactionlint --migrate-ignores` rewrites them into comments of jactionlint ([`migrate_zizmor_ignores`]).

use std::collections::{BTreeMap, BTreeSet};
use std::sync::LazyLock;

use jactionlint_core::Error;
use jactionlint_core::gofmt::go_quote;
use jactionlint_workflow::comments::CommentIndex;
use jactionlint_yaml::{Kind, Node};

use crate::construct::{Any, Ctor};
use crate::goregex::GoRegexp;
use crate::ignores::{ignore_target_end, is_comment_or_blank, is_sequence_item};
use crate::inline_ignore::{InlineIgnore, InlineIgnoreEntry, byte_offset_of_column, split_source_lines};
use crate::registry::lookup_rule;

/// `zizmorIgnoreRe`: the comment as zizmor matches it: fixed spacing, the rule list in brackets, then only white
/// space and free text (the reason).
static ZIZMOR_IGNORE_RE: LazyLock<GoRegexp> =
    LazyLock::new(|| GoRegexp::compile(r"# zizmor: ignore\[([^\]]*)\](?:\s(.*))?$").expect("valid regexp"));
static ZIZMOR_HEADER_KEY_RE: LazyLock<GoRegexp> =
    LazyLock::new(|| GoRegexp::compile(r":\s*(?:[&!]\S*\s*)*$").expect("valid regexp"));
static ZIZMOR_HEADER_BLOCK_RE: LazyLock<GoRegexp> =
    LazyLock::new(|| GoRegexp::compile(r"(?:^|[\s:])[|>][-+0-9]*$").expect("valid regexp"));
static ZIZMOR_VERSION_RE: LazyLock<GoRegexp> =
    LazyLock::new(|| GoRegexp::compile(r"^v?\d[\w.+-]*$").expect("valid regexp"));
static ZIZMOR_USES_RE: LazyLock<GoRegexp> =
    LazyLock::new(|| GoRegexp::compile(r"(?:^|[\s-])uses:\s").expect("valid regexp"));

/// A diagnostic of jactionlint which a zizmor audit name stands for (`zizmorAlias`).
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct ZizmorAlias {
    pub id: String,
    /// Narrows the alias to the diagnostics whose message contains it.
    pub message_contains: String,
    /// Narrows the alias to the diagnostics whose message starts with it.
    pub message_prefix: String,
}

impl ZizmorAlias {
    fn id(id: &str) -> ZizmorAlias {
        ZizmorAlias { id: id.to_string(), ..Default::default() }
    }

    /// `partial`: the alias stands for only some diagnostics of the ID.
    pub fn partial(&self) -> bool {
        !self.message_contains.is_empty() || !self.message_prefix.is_empty()
    }

    /// `selects`: the message is one of a diagnostic that the alias stands for.
    pub fn selects(&self, message: &str) -> bool {
        message.starts_with(&self.message_prefix) && message.contains(&self.message_contains)
    }
}

/// `zizmorAliases`: the zizmor audits whose findings jactionlint reports under another ID.
pub fn zizmor_aliases(name: &str) -> Vec<ZizmorAlias> {
    match name {
        "excessive-permissions" => vec![ZizmorAlias::id("missing-permissions")],
        "unsafe-checkout" => vec![ZizmorAlias {
            id: "untrusted-checkout".to_string(),
            message_contains: "allow-unsafe-pr-checkout".to_string(),
            message_prefix: "this step sets \"allow-unsafe-pr-checkout\"".to_string(),
        }],
        "unpinned-images" => vec![ZizmorAlias {
            id: "unpinned-uses".to_string(),
            message_contains: "docker image".to_string(),
            message_prefix: String::new(),
        }],
        _ => Vec::new(),
    }
}

/// The audit names which have an alias.
pub const ZIZMOR_ALIASED_AUDITS: &[&str] = &["excessive-permissions", "unsafe-checkout", "unpinned-images"];

/// `zizmorTargets`: the diagnostics which a zizmor audit name stands for. Empty for an audit without a counterpart.
pub fn zizmor_targets(name: &str) -> Vec<ZizmorAlias> {
    let mut ret = Vec::new();
    if lookup_rule(name).is_some() {
        ret.push(ZizmorAlias::id(name));
    }
    ret.extend(zizmor_aliases(name));
    ret
}

/// One `# zizmor: ignore[...]` comment of a source (`zizmorComment`).
#[derive(Debug, Clone)]
struct ZizmorComment {
    line: usize,
    /// The byte offset of "# zizmor: ignore[" in the line.
    start: usize,
    /// The byte offset of the '#' which opens the comment.
    hash: usize,
    inline: bool,
    /// The audit names and their 1-based columns in characters.
    names: Vec<(String, usize)>,
    reason: String,
}

/// `scanZizmorComments`: the zizmor ignore comments of the source. Only real comments count.
fn scan_zizmor_comments(src: &str, lines: &[&str]) -> Vec<ZizmorComment> {
    if !src.contains("zizmor") {
        return Vec::new();
    }
    let mut ret = Vec::new();
    for c in CommentIndex::new(src).all() {
        if c.line < 1 || c.line > lines.len() {
            continue;
        }
        let line = lines[c.line - 1];
        let hash = byte_offset_of_column(line, c.column);
        let Some(m) = ZIZMOR_IGNORE_RE.regex().captures(&line[hash..]) else { continue };
        let mut zc = ZizmorComment {
            line: c.line,
            start: hash + m.get(0).expect("match").start(),
            hash,
            inline: c.inline,
            names: Vec::new(),
            reason: m.get(2).map(|g| g.as_str().trim().to_string()).unwrap_or_default(),
        };
        let g = m.get(1).expect("group");
        let mut off = hash + g.start();
        let mut seen = BTreeSet::new();
        for raw in g.as_str().split(',') {
            let name = raw.trim();
            let at = off + raw.len() - raw.trim_start_matches([' ', '\t']).len();
            off += raw.len() + 1;
            // A name with white space in it is an invalid ignore for zizmor
            if name.is_empty() || name.contains([' ', '\t']) || !seen.insert(name.to_string()) {
                continue;
            }
            zc.names.push((name.to_string(), line[..at].chars().count() + 1));
        }
        ret.push(zc);
    }
    ret
}

fn indent_of(l: &str) -> usize {
    l.len() - l.trim_start_matches([' ', '\t']).len()
}

/// `zizmorHeaderRange`: the lines opened by a line whose content before the comment ends with a key without a value
/// or a block scalar header.
fn zizmor_header_range(lines: &[&str], c: &ZizmorComment) -> Option<(usize, usize)> {
    let i = c.line - 1;
    let head = lines[i][..c.hash].trim_end_matches([' ', '\t']);
    let is_key = ZIZMOR_HEADER_KEY_RE.is_match(head);
    if !c.inline || (!is_key && !ZIZMOR_HEADER_BLOCK_RE.is_match(head)) {
        return None;
    }
    // The key may sit behind "- " of a sequence item. Its children are indented deeper than the key.
    let mut col = indent_of(lines[i]);
    while lines[i][col..].starts_with("- ") {
        col += 2;
        col += indent_of(&lines[i][col..]);
    }
    let mut end = c.line;
    for (j, l) in lines.iter().enumerate().skip(i + 1) {
        let (cm, b) = is_comment_or_blank(l);
        if b || (cm && (is_key || indent_of(l) <= col)) {
            continue;
        }
        let ind = indent_of(l);
        if ind < col || (ind == col && !(is_key && is_sequence_item(l))) {
            break;
        }
        end = j + 1;
    }
    Some((c.line, end))
}

/// `parseZizmorIgnores`: the zizmor ignore comments of the source as ignores, each with its entries. The indexes of
/// the entries of the ignores are left empty: [`crate::inline_ignore::InlineIgnores::add_zizmor`] fills them.
pub(crate) fn parse_zizmor_ignores(src: &str) -> Vec<(InlineIgnore, Vec<InlineIgnoreEntry>)> {
    if !src.contains("zizmor") {
        return Vec::new();
    }
    let lines = split_source_lines(src);
    let mut ret = Vec::new();
    let mut structure: Option<ZizmorStructure> = None;
    for c in scan_zizmor_comments(src, &lines) {
        let mut ig = InlineIgnore { comment_line: c.line, ..Default::default() };
        let mut entries = Vec::new();
        for (name, col) in &c.names {
            let targets = zizmor_targets(name);
            if targets.is_empty() {
                continue;
            }
            entries.push(InlineIgnoreEntry::zizmor(c.line, *col, name, targets));
        }
        if entries.is_empty() {
            continue;
        }
        if let Some((s, e)) = zizmor_header_range(&lines, &c) {
            ig.start = s;
            ig.end = e;
        }
        let st = structure.get_or_insert_with(|| ZizmorStructure::scan(src, &lines));
        ig.scopes = st.scopes_of(c.line, &entries);
        ret.push((ig, entries));
    }
    ret
}

/// A range of lines, 1-based and inclusive (`zizmorRegion`).
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
struct Region {
    start: usize,
    end: usize,
}

impl Region {
    fn has(&self, line: usize) -> bool {
        self.start <= line && line <= self.end
    }
}

/// A range of lines in which a comment ignores the findings of some rules (`zizmorScope`).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ZizmorScope {
    /// The rule IDs. The alias narrows the scope to some findings of the rule; the default value means all.
    pub rules: BTreeMap<String, ZizmorAlias>,
    pub start: usize,
    pub end: usize,
}

impl ZizmorScope {
    /// `covers`: the finding is one that the scope ignores.
    pub fn covers(&self, err: &Error) -> bool {
        self.rules.get(&err.id).is_some_and(|p| p.selects(&err.message))
            && self.start <= err.line
            && err.line <= self.end
    }
}

const ZIZMOR_STEP_RULES: &[&str] = &[
    "template-injection",
    "artipacked",
    "unpinned-uses",
    "ref-version-mismatch",
    "superfluous-actions",
    "adhoc-packages",
];
const ZIZMOR_STEP_AUDITS: &[&str] = &["unsafe-checkout"];
const ZIZMOR_JOB_RULES: &[&str] = &["secrets-outside-env"];
const ZIZMOR_CALL_JOB_RULES: &[&str] = &["unpinned-uses", "ref-version-mismatch"];

#[derive(Debug, Clone, Default)]
struct ZizmorJob {
    region: Region,
    steps: Vec<Region>,
    uses: Region,
    secrets: Region,
}

/// Where the steps, jobs and triggers of a source are (`zizmorStructure`).
#[derive(Debug, Clone, Default)]
struct ZizmorStructure {
    on: Region,
    jobs: Vec<ZizmorJob>,
    /// The steps of a composite action.
    steps: Vec<Region>,
}

/// `regionEnd`: the last line of the region which starts at `start`: up to the next sibling (without the blank lines
/// before it), or for the last sibling, the lines nested under it and the comments which follow.
fn region_end(lines: &[&str], start: usize, next_start: usize) -> usize {
    if next_start > 0 {
        let mut e = next_start - 1;
        while e > start {
            if !is_comment_or_blank(lines[e - 1]).1 {
                break;
            }
            e -= 1;
        }
        return e;
    }
    let mut e = ignore_target_end(lines, start - 1);
    while e < lines.len() {
        if !is_comment_or_blank(lines[e]).0 {
            break;
        }
        e += 1;
    }
    e
}

fn child_pairs(n: Option<&Node>) -> Vec<(&Node, &Node)> {
    match n {
        Some(n) if n.kind == Kind::Mapping => {
            n.content.chunks(2).filter(|p| p.len() == 2).map(|p| (&*p[0], &*p[1])).collect()
        }
        _ => Vec::new(),
    }
}

fn pair_regions(lines: &[&str], keys: &[&Node], parent_end: usize) -> Vec<Region> {
    keys.iter()
        .enumerate()
        .map(|(i, k)| {
            let next = keys.get(i + 1).map(|n| n.line).unwrap_or(0);
            let mut r = Region { start: k.line, end: region_end(lines, k.line, next) };
            if next == 0 && parent_end > 0 {
                r.end = r.end.max(parent_end);
            }
            r
        })
        .collect()
}

fn item_regions(lines: &[&str], seq: &Node) -> Vec<Region> {
    if seq.kind != Kind::Sequence {
        return Vec::new();
    }
    seq.content
        .iter()
        .enumerate()
        .map(|(i, it)| {
            if it.line < 1 || it.line > lines.len() {
                return Region::default();
            }
            let next = seq.content.get(i + 1).map(|n| n.line).unwrap_or(0);
            Region { start: it.line, end: region_end(lines, it.line, next) }
        })
        .collect()
}

impl ZizmorStructure {
    /// `scanZizmorStructure`.
    fn scan(src: &str, lines: &[&str]) -> ZizmorStructure {
        let mut st = ZizmorStructure::default();
        let Ok(doc) = jactionlint_yaml::load(src) else { return st };
        let Some(root) = doc.root.content.first() else { return st };
        let pairs = child_pairs(Some(root));
        let keys: Vec<&Node> = pairs.iter().map(|p| p.0).collect();
        let regions = pair_regions(lines, &keys, 0);
        for (i, (k, v)) in pairs.iter().enumerate() {
            match k.value.as_str() {
                "on" | "true" => st.on = regions[i],
                "runs" => {
                    for (kk, vv) in child_pairs(Some(v)) {
                        if kk.value == "steps" {
                            st.steps = item_regions(lines, vv);
                        }
                    }
                }
                "jobs" => {
                    let jpairs = child_pairs(Some(v));
                    let jkeys: Vec<&Node> = jpairs.iter().map(|p| p.0).collect();
                    let jrs = pair_regions(lines, &jkeys, regions[i].end);
                    for (j, (_, jv)) in jpairs.iter().enumerate() {
                        let mut job = ZizmorJob { region: jrs[j], ..Default::default() };
                        let ps = child_pairs(Some(jv));
                        let pkeys: Vec<&Node> = ps.iter().map(|p| p.0).collect();
                        let prs = pair_regions(lines, &pkeys, jrs[j].end);
                        for (p, (kk, vv)) in ps.iter().enumerate() {
                            match kk.value.as_str() {
                                "steps" => job.steps = item_regions(lines, vv),
                                "uses" => job.uses = prs[p],
                                "secrets" => job.secrets = prs[p],
                                _ => {}
                            }
                        }
                        st.jobs.push(job);
                    }
                }
                _ => {}
            }
        }
        st
    }

    /// `zizmorScopesOf`: the regions which a comment on the line covers besides its own line.
    fn scopes_of(&self, line: usize, entries: &[InlineIgnoreEntry]) -> Vec<ZizmorScope> {
        let mut ret = Vec::new();
        let add = |ret: &mut Vec<ZizmorScope>, set: &[&str], r: Region| {
            let mut rules = BTreeMap::new();
            for e in entries {
                for t in &e.targets {
                    if set.contains(&t.id.as_str()) {
                        rules.insert(t.id.clone(), ZizmorAlias::default());
                    }
                }
            }
            if !rules.is_empty() {
                ret.push(ZizmorScope { rules, start: r.start, end: r.end });
            }
        };
        // the audits that stand for some findings of a rule get a scope for those findings only
        let add_audits = |ret: &mut Vec<ZizmorScope>, r: Region| {
            for e in entries {
                if !ZIZMOR_STEP_AUDITS.contains(&e.zizmor.as_str()) {
                    continue;
                }
                for t in &e.targets {
                    ret.push(ZizmorScope {
                        rules: BTreeMap::from([(t.id.clone(), t.clone())]),
                        start: r.start,
                        end: r.end,
                    });
                }
            }
        };
        for s in &self.steps {
            if s.has(line) {
                add(&mut ret, ZIZMOR_STEP_RULES, *s);
                add_audits(&mut ret, *s);
            }
        }
        for j in &self.jobs {
            if !j.region.has(line) {
                continue;
            }
            for s in &j.steps {
                if s.has(line) {
                    add(&mut ret, ZIZMOR_STEP_RULES, *s);
                    add_audits(&mut ret, *s);
                }
            }
            add(&mut ret, ZIZMOR_JOB_RULES, j.region);
            if j.steps.is_empty() {
                add(&mut ret, ZIZMOR_CALL_JOB_RULES, j.region);
            }
            if j.uses.has(line) || j.secrets.has(line) {
                add(&mut ret, &["secrets-inherit"], j.region);
            }
        }
        if self.on.has(line) {
            add(&mut ret, &["dangerous-triggers"], self.on);
        }
        ret
    }
}

/// The data of the first YAML document of the source, as `yaml.Unmarshal` into `any` gives it, or `None` when it
/// does not decode.
pub(crate) fn yaml_data(src: &str) -> Option<Any> {
    let doc = jactionlint_yaml::load(src).ok()?;
    // yaml.v4 fails to decode an anchor which contains an alias of itself
    if !doc.recursive_aliases.is_empty() {
        return None;
    }
    let Some(root) = doc.root.content.first() else { return Some(Any::Null) };
    let mut c = Ctor::default();
    let v = c.any(root);
    c.result().ok()?;
    Some(v)
}

/// `sameYAMLData`: both sources hold the same YAML data. Comments do not count.
pub fn same_yaml_data(a: &str, b: &str) -> bool {
    match (yaml_data(a), yaml_data(b)) {
        (Some(x), Some(y)) => x == y,
        _ => false,
    }
}

/// A zizmor ignore comment which was not migrated, or not entirely, and why (`zizmorSkip`). `line` is 0 for the whole
/// file.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ZizmorSkip {
    pub line: usize,
    pub reason: String,
}

/// `migrationIDs`: the rules which replace the audit in an ignore comment. Empty when it cannot be migrated.
fn migration_ids(name: &str) -> Vec<String> {
    let aliases = zizmor_aliases(name);
    if aliases.iter().any(|a| a.partial()) {
        return Vec::new(); // covers only part of the findings of a rule: the zizmor comment stays
    }
    let mut ret = Vec::new();
    if lookup_rule(name).is_some() {
        ret.push(name.to_string());
    }
    for a in aliases {
        if lookup_rule(&a.id).is_some() && !ret.contains(&a.id) {
            ret.push(a.id);
        }
    }
    ret
}

/// `keptReason`: why the audit names stay in the zizmor comment.
fn kept_reason(names: &[String]) -> String {
    let (mut no_rule, mut partial) = (Vec::new(), Vec::new());
    for n in names {
        if lookup_rule(n).is_none() && zizmor_aliases(n).is_empty() {
            no_rule.push(n.as_str());
        } else {
            partial.push(n.as_str());
        }
    }
    let mut parts = Vec::new();
    if !no_rule.is_empty() {
        parts.push(format!("jactionlint has no rule for {}", no_rule.join(", ")));
    }
    for n in partial {
        let mut part = format!("{n} covers only a part of the findings of a rule");
        if let Some(a) = zizmor_aliases(n).into_iter().find(|a| !a.message_contains.is_empty()) {
            part = format!(
                "{n} stands for only the {} findings of {}, which a comment above cannot select",
                a.message_contains, a.id
            );
        }
        parts.push(part);
    }
    parts.join("; ")
}

/// `onNameKey`: the text of a line before its comment is the "name:" key of a step.
fn on_name_key(head: &str) -> bool {
    let head = head.trim();
    head.strip_prefix('-').unwrap_or(head).trim().starts_with("name:")
}

/// `MigrateZizmorIgnores`: the trailing `# zizmor: ignore[...]` comments rewritten into `# jactionlint ignore=...`
/// comments on the line above, with the new content, the audit names which were migrated, and the comments which
/// were not. The source comes back unchanged when nothing can be migrated, or when the rewritten file would not
/// have the same YAML data.
pub fn migrate_zizmor_ignores(src: &str) -> (String, Vec<String>, Vec<ZizmorSkip>) {
    if !src.contains("zizmor") {
        return (src.to_string(), Vec::new(), Vec::new());
    }
    let mut skipped = Vec::new();
    let skip = |line: usize, reason: String| ZizmorSkip { line, reason };
    let raw: Vec<&str> = src.split_inclusive('\n').collect();
    let lines = split_source_lines(src);

    let mut migrated: Vec<String> = Vec::new();
    let mut by_line: BTreeMap<usize, Vec<String>> = BTreeMap::new();
    let mut replaced: BTreeMap<usize, String> = BTreeMap::new();
    for c in scan_zizmor_comments(src, &lines) {
        if !c.inline {
            skipped.push(skip(
                c.line,
                "the comment is on a line of its own, and only a trailing comment is migrated".to_string(),
            ));
            continue;
        }
        let (mut ids, mut kept, mut moved): (Vec<String>, Vec<String>, Vec<String>) = Default::default();
        for (n, _) in &c.names {
            let found = migration_ids(n);
            if found.is_empty() {
                kept.push(n.clone());
                continue;
            }
            moved.push(n.clone());
            for id in found {
                if !ids.contains(&id) {
                    ids.push(id);
                }
            }
        }
        if moved.is_empty() {
            skipped.push(skip(c.line, format!("{}, so the zizmor comment stays", kept_reason(&kept))));
            continue;
        }
        let want_end = zizmor_header_range(&lines, &c).map(|(_, e)| e).unwrap_or(c.line);
        if ignore_target_end(&lines, c.line - 1) != want_end {
            let advice = if on_name_key(&lines[c.line - 1][..c.start]) {
                "Move it to a later key of the step than \"name:\" or keep it"
            } else {
                "Move it to a later key of the step (for instance \"name:\") or keep it"
            };
            skipped.push(skip(
                c.line,
                format!(
                    "the comment is on the first key of a step with more keys, and a comment above would cover the whole step. {advice}"
                ),
            ));
            continue;
        }
        migrated.extend(moved);
        if !kept.is_empty() {
            skipped.push(skip(c.line, format!("{}, so these names stay in the zizmor comment", kept_reason(&kept))));
        }

        let line = lines[c.line - 1];
        let head = line[..c.start].trim_end_matches([' ', '\t']);
        // The version after the comment of a "uses:" line is the version comment of Renovate and Dependabot
        let mut reason = c.reason.clone();
        let mut tail = String::new();
        let (first, rest) = reason.split_once(' ').unwrap_or((reason.as_str(), ""));
        if ZIZMOR_VERSION_RE.is_match(first) && ZIZMOR_USES_RE.is_match(&format!("{head} ")) {
            tail = format!(" # {first}");
            reason = rest.trim().to_string();
        }
        if !kept.is_empty() {
            tail.push_str(&format!(" # zizmor: ignore[{}]", kept.join(",")));
            if !reason.is_empty() {
                tail.push(' ');
                tail.push_str(&reason);
            }
        }
        replaced.insert(c.line, format!("{head}{tail}"));

        let indent = &line[..indent_of(line)];
        let mut ins = Vec::new();
        if !reason.is_empty() && kept.is_empty() {
            ins.push(format!("{indent}# {reason}"));
        }
        ins.push(format!("{indent}# jactionlint ignore={}", ids.join(",")));
        by_line.insert(c.line, ins);
    }
    if migrated.is_empty() {
        return (src.to_string(), Vec::new(), skipped);
    }

    let mut out = String::with_capacity(src.len() + 64);
    for (i, r) in raw.iter().enumerate() {
        let n = i + 1;
        let mut body = *r;
        let mut eol = String::new();
        if let Some(b) = body.strip_suffix('\n') {
            eol.push('\n');
            body = b;
        }
        if let Some(b) = body.strip_suffix('\r') {
            eol.insert(0, '\r');
            body = b;
        }
        for l in by_line.get(&n).into_iter().flatten() {
            out.push_str(l);
            out.push_str(&eol);
            if eol.is_empty() {
                out.push('\n'); // last line without a terminator
            }
        }
        match replaced.get(&n) {
            Some(s) => out.push_str(s),
            None => out.push_str(body),
        }
        out.push_str(&eol);
    }

    if !same_yaml_data(src, &out) {
        skipped.push(skip(
            0,
            "the rewritten file would not have the same YAML data, so the file was not changed".to_string(),
        ));
        return (src.to_string(), Vec::new(), skipped);
    }
    (out, migrated, skipped)
}

/// `migrateZizmorIgnoreFiles`: [`migrate_zizmor_ignores`] on the files, writing the ones which changed with `write`
/// (which keeps the mode of the file, as `writeFileKeepingMode`). It returns the migrated audit names of the files
/// which changed and the skipped comments, by path.
#[allow(clippy::type_complexity)]
pub fn migrate_zizmor_ignore_files(
    paths: &[String],
    write: &mut dyn FnMut(&str, &[u8]) -> Result<(), String>,
) -> Result<(BTreeMap<String, Vec<String>>, BTreeMap<String, Vec<ZizmorSkip>>), String> {
    let mut ret = BTreeMap::new();
    let mut skips = BTreeMap::new();
    for p in paths {
        let src = crate::gopath::read_file(p).map_err(|(_, msg)| format!("could not read {}: {msg}", go_quote(p)))?;
        let src = String::from_utf8_lossy(&src);
        let (out, names, skipped) = migrate_zizmor_ignores(&src);
        if !skipped.is_empty() {
            skips.insert(p.clone(), skipped);
        }
        if names.is_empty() {
            continue;
        }
        write(p, out.as_bytes())?;
        ret.insert(p.clone(), names);
    }
    Ok((ret, skips))
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::Config;
    use crate::inline_ignore::InlineIgnores;

    const INJ: &str = "echo ${{ github.event.issue.title }}";

    fn workflow(steps: &[&str]) -> String {
        format!("on: push\njobs:\n  j:\n    runs-on: ubuntu-latest\n    steps:\n{}", steps.concat())
    }

    /// The template-injection findings at the lines of the expressions which remain after the ignores.
    fn remaining(src: &str) -> Vec<usize> {
        let errs: Vec<Error> = src
            .split('\n')
            .enumerate()
            .filter(|(_, l)| l.contains("${{ github.event.issue.title }}"))
            .map(|(i, _)| Error {
                id: "template-injection".into(),
                message: "untrusted".into(),
                line: i + 1,
                end_line: i + 1,
                ..Default::default()
            })
            .collect();
        let mut ig = InlineIgnores::parse(src);
        ig.add_zizmor(src);
        ig.filter(errs).iter().map(|e| e.line).collect()
    }

    #[test]
    fn placements() {
        let r = |s: &str| format!("      - run: {INJ}{s}\n");
        let tests: Vec<(String, Vec<usize>)> = vec![
            (r(""), vec![6]),
            (r(" # zizmor: ignore[template-injection]"), vec![]),
            (r(" # zizmor: ignore[template-injection] it is safe here"), vec![]),
            (r(" # v1 # zizmor: ignore[template-injection]"), vec![]),
            (r(" # zizmor: ignore[artipacked,template-injection]"), vec![]),
            (r(" # zizmor: ignore[artipacked,  template-injection ,x]"), vec![]),
            (r(" # zizmor: ignore[,template-injection,,template-injection]"), vec![]),
            (r(" # zizmor: ignore[artipacked]"), vec![6]),
            (r(" # zizmor: ignore[no-such-audit]"), vec![6]),
            (r(" # zizmor: ignore"), vec![6]),
            (r(" # zizmor: ignore[]"), vec![6]),
            (r(" # zizmor: ignore[template-injection"), vec![6]),
            (r(" # zizmor: ignore[artipacked template-injection]"), vec![6]),
            (r(" # zizmor: ignore[template-injection]reason"), vec![6]),
            (r(" # zizmor:ignore[template-injection]"), vec![6]),
            (r(" #zizmor: ignore[template-injection]"), vec![6]),
            (r(" #  zizmor: ignore[template-injection]"), vec![6]),
            (format!("      # zizmor: ignore[template-injection]\n      - run: {INJ}\n"), vec![7]),
            (format!("      - name: x\n        # zizmor: ignore[template-injection]\n        run: {INJ}\n"), vec![]),
            (format!("      - name: x\n        # zizmor: ignore[artipacked]\n        run: {INJ}\n"), vec![8]),
            (
                format!("      - run: {INJ}\n        env:\n          A: b # zizmor: ignore[template-injection]\n"),
                vec![],
            ),
            (format!("      - name: x # zizmor: ignore[template-injection]\n        run: {INJ}\n"), vec![]),
            (format!("      - run: {INJ}\n      # zizmor: ignore[template-injection]\n      - run: echo\n"), vec![]),
            (format!("      - run: {INJ}\n      - run: echo # zizmor: ignore[template-injection]\n"), vec![6]),
            (
                format!("      - run: | # zizmor: ignore[template-injection]\n          {INJ}\n          echo b\n"),
                vec![],
            ),
            (
                format!("      - run: > # zizmor: ignore[template-injection]\n          echo a\n          {INJ}\n"),
                vec![],
            ),
            (
                format!(
                    "      - name: x\n        run: | # zizmor: ignore[template-injection]\n          echo a\n          {INJ}\n"
                ),
                vec![],
            ),
            (format!("      - run: | # note # zizmor: ignore[template-injection]\n          {INJ}\n"), vec![]),
            (format!("      - run: |- # keep # zizmor: ignore[template-injection]\n          {INJ}\n"), vec![]),
            (format!("      - run: |- # zizmor: ignore[template-injection]\n          {INJ}\n"), vec![]),
            (
                format!("      - run: | # zizmor: ignore[template-injection]\n          echo a\n      - run: {INJ}\n"),
                vec![8],
            ),
            (
                format!("      - env: # zizmor: ignore[template-injection]\n          A: b\n        run: {INJ}\n"),
                vec![],
            ),
            (format!("      - run: &cmd {INJ} # zizmor: ignore[template-injection]\n"), vec![]),
            (format!("      - run: \"{INJ}\" # zizmor: ignore[template-injection]\n"), vec![]),
            (format!("      - {{run: \"{INJ}\"}} # zizmor: ignore[template-injection]\n"), vec![]),
            (format!("      - run: \"{INJ} # zizmor: ignore[template-injection]\"\n"), vec![6]),
            (format!("      - run: |\n          {INJ} # zizmor: ignore[template-injection]\n"), vec![7]),
            (format!("      - run: |\n          # zizmor: ignore[template-injection]\n          {INJ}\n"), vec![8]),
            (format!("      - run: |\n          {INJ}\n        # zizmor: ignore[template-injection]\n"), vec![]),
        ];
        for (step, want) in tests {
            let src = workflow(&[&step]);
            assert_eq!(remaining(&src), want, "{step:?}");
        }
    }

    #[test]
    fn crlf() {
        let src = workflow(&[
            &format!("      - run: {INJ} # zizmor: ignore[template-injection]\n"),
            &format!("      - run: | # zizmor: ignore[template-injection]\n          {INJ}\n"),
            &format!("      - run: |\n          {INJ} # zizmor: ignore[template-injection]\n"),
        ])
        .replace('\n', "\r\n");
        assert_eq!(remaining(&src), [10]);
    }

    /// A byte order mark before the first key does not hide it: the comment on a trigger still covers `on`, as in
    /// v2, whose YAML reader skips the mark.
    #[test]
    fn byte_order_mark() {
        let src = "on:\n  pull_request_target: # zizmor: ignore[dangerous-triggers]\njobs:\n  a:\n    runs-on: ubuntu-latest\n    steps:\n      - run: echo hi # zizmor: ignore[template-injection]\n";
        let scopes = |src: &str| -> Vec<Vec<ZizmorScope>> {
            parse_zizmor_ignores(src).into_iter().map(|(ig, _)| ig.scopes).collect()
        };
        let want = scopes(src);
        assert_eq!(want[0].len(), 1);
        assert_eq!((want[0][0].start, want[0][0].end), (1, 2));
        assert_eq!(scopes(&format!("\u{feff}{src}")), want);
    }

    #[test]
    fn multi_line_region() {
        let ig = InlineIgnore { comment_line: 4, ..Default::default() };
        for (line, end, want) in
            [(3, 5, true), (4, 4, true), (4, 6, true), (2, 4, true), (5, 6, false), (1, 3, false), (5, 0, false)]
        {
            let e = Error { line, end_line: end, ..Default::default() };
            assert_eq!(ig.covers(&e), want, "{line}-{end}");
        }
    }

    #[test]
    fn header_range() {
        let src = "on: # zizmor: ignore[template-injection]\n  push:\n    branches: [a]\n\n# comment\n  workflow_dispatch:\njobs:\n  j:\n    steps: # zizmor: ignore[template-injection]\n    - run: a\n    - run: |\n        b\n    timeout-minutes: 1\n  k:\n    steps:\n      - run: | # zizmor: ignore[template-injection]\n          b\n        shell: bash\n      - run: c # zizmor: ignore[template-injection]\n";
        let have: Vec<String> = parse_zizmor_ignores(src)
            .iter()
            .map(|(ig, _)| format!("{}:{}-{}", ig.comment_line, ig.start, ig.end))
            .collect();
        assert_eq!(have, ["1:1-6", "9:9-12", "16:16-17", "19:0-0"]);
    }

    #[test]
    fn aliases() {
        for (name, want) in [
            ("template-injection", "template-injection"),
            ("excessive-permissions", "missing-permissions"),
            ("unpinned-images", "unpinned-uses"),
            ("unpinned-uses", "unpinned-uses"),
            ("unsafe-checkout", "untrusted-checkout"),
        ] {
            assert!(zizmor_targets(name).iter().any(|a| a.id == want), "{name}");
        }
        assert!(zizmor_targets("no-such-audit").is_empty());
        for name in ZIZMOR_ALIASED_AUDITS {
            for a in zizmor_aliases(name) {
                assert!(lookup_rule(&a.id).is_some(), "{name} -> {}", a.id);
            }
        }
        // the alias of excessive-permissions suppresses missing-permissions
        let src =
            workflow(&["      - run: echo\n"]).replace("  j:\n", "  j: # zizmor: ignore[excessive-permissions]\n");
        let mut ig = InlineIgnores::parse(&src);
        ig.add_zizmor(&src);
        let e = Error { id: "missing-permissions".into(), line: 3, end_line: 3, ..Default::default() };
        assert!(ig.filter(vec![e]).is_empty());
    }

    #[test]
    fn message_filter() {
        let e = InlineIgnoreEntry::zizmor(1, 1, "unpinned-images", zizmor_targets("unpinned-images"));
        let err = |m: &str| Error { id: "unpinned-uses".into(), message: m.into(), ..Default::default() };
        assert!(e.matches(&err("docker image must be pinned to a digest")));
        assert!(!e.matches(&err("action must be pinned to a full-length commit SHA")));
    }

    /// The Go tests run with the correctness profile when the config sets none (implicitProfile in TestMain).
    fn cfg(src: &str) -> Config {
        crate::parse_config(format!("profile: correctness\n{src}").as_bytes()).unwrap()
    }

    fn unused(cfg: &Config, src: &str, online: bool) -> Vec<String> {
        let mut ig = InlineIgnores::parse(src);
        ig.add_zizmor(src);
        ig.filter(Vec::new());
        ig.unused(cfg, online, &BTreeSet::new())
            .iter()
            .map(|e| format!("{}:{} {}", e.line, e.column, e.message))
            .collect()
    }

    #[test]
    fn unused_ignore() {
        let plain = cfg("rules:\n  unused-ignore: warn\n  unpinned-uses: error\n");
        assert!(
            unused(&plain, &workflow(&["      - run: echo ok # zizmor: ignore[template-injection]\n"]), false)
                .is_empty()
        );
        assert_eq!(
            unused(
                &plain,
                &workflow(&["      # jactionlint ignore=template-injection\n      - run: echo ok\n"]),
                false
            )
            .len(),
            1
        );
        let on = cfg("rules:\n  unused-ignore: {level: warn, zizmor: true}\n  unpinned-uses: error\n");
        let step = |c: &str| workflow(&[&format!("      - run: echo ok {c}\n")]);
        assert_eq!(
            unused(&on, &step("# zizmor: ignore[template-injection]"), false),
            ["6:39 zizmor ignore comment for \"template-injection\" did not suppress any error. remove it"]
        );
        assert!(unused(&on, &step("# zizmor: ignore[no-such-audit]"), false).is_empty());
        let off = cfg(
            "rules:\n  unused-ignore: {level: warn, zizmor: true}\n  template-injection: off\n  missing-permissions: off\n",
        );
        for c in ["# zizmor: ignore[template-injection]", "# zizmor: ignore[excessive-permissions]"] {
            assert!(unused(&off, &step(c), false).is_empty(), "{c}");
        }
        let offline = cfg("rules:\n  unused-ignore: {level: warn, zizmor: true}\n");
        assert!(unused(&offline, &step("# zizmor: ignore[impostor-commit]"), false).is_empty());
        assert_eq!(unused(&offline, &step("# zizmor: ignore[impostor-commit]"), true).len(), 1);

        // a mix reports only the stale name of the mapped rules, with its position
        let src = workflow(&[&format!(
            "      - run: {INJ} # zizmor: ignore[no-such-audit, template-injection, unpinned-images]\n"
        )]);
        let mut ig = InlineIgnores::parse(&src);
        ig.add_zizmor(&src);
        let e = Error { id: "template-injection".into(), line: 6, end_line: 6, ..Default::default() };
        assert!(ig.filter(vec![e]).is_empty());
        let us = ig.unused(&on, false, &BTreeSet::new());
        assert_eq!(us.len(), 1);
        assert!(us[0].message.contains("zizmor ignore comment for \"unpinned-images\""));
        assert_eq!(us[0].column, src.split('\n').nth(5).unwrap().find("unpinned-images").unwrap() + 1);
        assert!(us[0].fix.is_none() && us[0].no_fix.is_some());
    }

    #[test]
    fn migrate() {
        let tests: &[(&str, &str, &str)] = &[
            (
                "jobs:\n  j:\n    steps:\n      - uses: a/b@v1 # zizmor: ignore[unpinned-uses]\n",
                "jobs:\n  j:\n    steps:\n      # jactionlint ignore=unpinned-uses\n      - uses: a/b@v1\n",
                "unpinned-uses",
            ),
            (
                "a:\n  - uses: a/b@abc # v2.9.2 # zizmor: ignore[unpinned-uses,cache-poisoning]\n",
                "a:\n  # jactionlint ignore=unpinned-uses,cache-poisoning\n  - uses: a/b@abc # v2.9.2\n",
                "unpinned-uses, cache-poisoning",
            ),
            (
                "a:\n  - uses: a/b@v1 # zizmor: ignore[unpinned-uses]\n    with:\n      x: 1\n",
                "a:\n  - uses: a/b@v1 # zizmor: ignore[unpinned-uses]\n    with:\n      x: 1\n",
                "",
            ),
            (
                "a:\n  - name: x\n    uses: a/b@v1 # zizmor: ignore[unpinned-uses]\n    with:\n      x: 1\n",
                "a:\n  - name: x\n    # jactionlint ignore=unpinned-uses\n    uses: a/b@v1\n    with:\n      x: 1\n",
                "unpinned-uses",
            ),
            (
                "a:\n  - name: x\n    uses: a/b@v1 # zizmor: ignore[unpinned-uses]\n",
                "a:\n  - name: x\n    # jactionlint ignore=unpinned-uses\n    uses: a/b@v1\n",
                "unpinned-uses",
            ),
            (
                "a:\n  - name: x\n    with: # zizmor: ignore[unpinned-uses]\n      x: 1\n",
                "a:\n  - name: x\n    # jactionlint ignore=unpinned-uses\n    with:\n      x: 1\n",
                "unpinned-uses",
            ),
            (
                "a:\n  - name: x\n    uses: a/b@abc # zizmor: ignore[unpinned-uses] v6\n",
                "a:\n  - name: x\n    # jactionlint ignore=unpinned-uses\n    uses: a/b@abc # v6\n",
                "unpinned-uses",
            ),
            (
                "a:\n  - uses: a/b@abc # zizmor: ignore[unpinned-uses] v6.0.1 pinned on purpose\n",
                "a:\n  # pinned on purpose\n  # jactionlint ignore=unpinned-uses\n  - uses: a/b@abc # v6.0.1\n",
                "unpinned-uses",
            ),
            (
                "a:\n  - uses: a/b@abc # zizmor: ignore[unpinned-uses,no-such-audit] v6\n",
                "a:\n  # jactionlint ignore=unpinned-uses\n  - uses: a/b@abc # v6 # zizmor: ignore[no-such-audit]\n",
                "unpinned-uses",
            ),
            (
                "a:\n  - run: x # zizmor: ignore[template-injection] v6\n",
                "a:\n  # v6\n  # jactionlint ignore=template-injection\n  - run: x\n",
                "template-injection",
            ),
            (
                "a:\n  - run: | # zizmor: ignore[template-injection]\n      echo\n    shell: bash\n",
                "a:\n  - run: | # zizmor: ignore[template-injection]\n      echo\n    shell: bash\n",
                "",
            ),
            (
                "a:\n  - name: x\n    run: | # zizmor: ignore[template-injection]\n      echo\n    shell: bash\n",
                "a:\n  - name: x\n    # jactionlint ignore=template-injection\n    run: |\n      echo\n    shell: bash\n",
                "template-injection",
            ),
            (
                "a:\n  - uses: docker://alpine:3 # zizmor: ignore[unpinned-images]\n",
                "a:\n  - uses: docker://alpine:3 # zizmor: ignore[unpinned-images]\n",
                "",
            ),
            (
                "a:\n  - uses: a/b@abc # v2.9.2 # zizmor: ignore[unpinned-uses,no-such-audit]\n",
                "a:\n  # jactionlint ignore=unpinned-uses\n  - uses: a/b@abc # v2.9.2 # zizmor: ignore[no-such-audit]\n",
                "unpinned-uses",
            ),
            (
                "on: # zizmor: ignore[excessive-permissions,unpinned-uses] it is fine\n  push:\n",
                "# it is fine\n# jactionlint ignore=excessive-permissions,missing-permissions,unpinned-uses\non:\n  push:\n",
                "excessive-permissions, unpinned-uses",
            ),
            (
                "steps:\n  - run: | # zizmor: ignore[template-injection]\n      echo\n",
                "steps:\n  # jactionlint ignore=template-injection\n  - run: |\n      echo\n",
                "template-injection",
            ),
            (
                "steps:\r\n  - run: x # zizmor: ignore[template-injection] why\r\n",
                "steps:\r\n  # why\r\n  # jactionlint ignore=template-injection\r\n  - run: x\r\n",
                "template-injection",
            ),
            (
                "a: b # zizmor: ignore[template-injection]",
                "# jactionlint ignore=template-injection\na: b",
                "template-injection",
            ),
        ];
        for (input, want, names) in tests {
            let (out, have, _) = migrate_zizmor_ignores(input);
            assert_eq!(out, *want, "{input:?}");
            assert_eq!(have.join(", "), *names, "{input:?}");
            let (again, names, _) = migrate_zizmor_ignores(&out);
            assert_eq!(again, out, "not idempotent: {input:?}");
            assert!(names.is_empty());
        }
    }

    #[test]
    fn migrate_leaves_alone() {
        for input in [
            "a: b\n",
            "a: b # zizmor: ignore[no-such-audit]\n",
            "# zizmor: ignore[template-injection]\na: b\n",
            "a: |\n  x # zizmor: ignore[template-injection]\n",
            "a: \"x # zizmor: ignore[template-injection]\"\n",
            "a: b # zizmor:ignore[template-injection]\n",
            "a: b # zizmor: ignore\n",
            // Inserting a comment line would end the plain scalar
            "a: b\n  c # zizmor: ignore[template-injection]\n",
        ] {
            let (out, names, _) = migrate_zizmor_ignores(input);
            assert_eq!(out, input);
            assert!(names.is_empty(), "{input:?}");
        }
    }

    #[test]
    fn migrate_keeps_result() {
        let src = workflow(&[
            &format!("      - run: {INJ} # zizmor: ignore[template-injection] checked\n"),
            &format!("      - run: | # zizmor: ignore[template-injection]\n          {INJ}\n"),
            &format!("      - run: {INJ}\n"),
        ]);
        assert_eq!(remaining(&src), [9]);
        let (out, names, _) = migrate_zizmor_ignores(&src);
        assert_eq!(names.len(), 2);
        assert_eq!(remaining(&out), [12]);
    }

    #[test]
    fn migrate_reports_skips() {
        let src = "a:\n  - uses: a/b@v1 # zizmor: ignore[unpinned-uses]\n    with:\n      x: 1\n  - run: x # zizmor: ignore[no-such-audit]\n  - name: y\n    run: x # zizmor: ignore[template-injection,no-such-audit]\n";
        let (_, names, skips) = migrate_zizmor_ignores(src);
        assert_eq!(names.len(), 1);
        let want = BTreeMap::from([
            (2, "first key of a step"),
            (5, "no rule for no-such-audit"),
            (7, "no rule for no-such-audit"),
        ]);
        assert_eq!(skips.len(), want.len());
        for s in skips {
            assert!(s.reason.contains(want[&s.line]), "{}: {}", s.line, s.reason);
        }
    }

    #[test]
    fn migrate_files() {
        let dir = std::env::temp_dir().join(format!("jal-zizmor-{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        let p = dir.join("w.yml").to_string_lossy().into_owned();
        let other = dir.join("o.yml").to_string_lossy().into_owned();
        std::fs::write(&p, "a: b # zizmor: ignore[template-injection]\n").unwrap();
        std::fs::write(&other, "a: b\n").unwrap();
        let mut write = |path: &str, b: &[u8]| std::fs::write(path, b).map_err(|e| e.to_string());
        let (res, _) = migrate_zizmor_ignore_files(&[p.clone(), other.clone()], &mut write).unwrap();
        assert_eq!(res.len(), 1);
        assert_eq!(res[&p].len(), 1);
        let (res, _) = migrate_zizmor_ignore_files(&[p.clone(), other], &mut write).unwrap();
        assert!(res.is_empty());
        let missing = dir.join("none.yml").to_string_lossy().into_owned();
        let err = migrate_zizmor_ignore_files(std::slice::from_ref(&missing), &mut write).unwrap_err();
        assert_eq!(err, format!("could not read {}: open {missing}: no such file or directory", go_quote(&missing)));
        std::fs::remove_dir_all(&dir).unwrap();
    }

    #[test]
    fn scopes() {
        let call = |body: &str| format!("on: push\npermissions: {{}}\njobs:\n  a:\n{body}");
        let e = |id: &str, line: usize| Error { id: id.into(), line, end_line: line, ..Default::default() };
        let run = |src: &str, errs: Vec<Error>| -> Vec<String> {
            let mut ig = InlineIgnores::parse(src);
            ig.add_zizmor(src);
            ig.filter(errs).iter().map(|e| format!("{} {}", e.line, e.id)).collect()
        };
        // secrets-inherit at the line of "secrets:", unpinned-uses at the line of "uses:"
        let src = call(
            "    uses: o/r/.github/workflows/x.yml@main\n    secrets: inherit # zizmor: ignore[secrets-inherit]\n",
        );
        assert_eq!(run(&src, vec![e("secrets-inherit", 5), e("unpinned-uses", 5)]), ["5 unpinned-uses"]);
        let src = call(
            "    secrets: inherit # zizmor: ignore[secrets-inherit]\n    uses: o/r/.github/workflows/x.yml@main\n",
        );
        assert_eq!(run(&src, vec![e("secrets-inherit", 6), e("unpinned-uses", 6)]), ["6 unpinned-uses"]);
        let src = call(
            "    uses: o/r/.github/workflows/x.yml@main\n    secrets: inherit\n    # zizmor: ignore[secrets-inherit]\n",
        );
        assert_eq!(run(&src, vec![e("secrets-inherit", 5), e("unpinned-uses", 5)]), ["5 unpinned-uses"]);
        let src = call(
            "    uses: o/r/.github/workflows/x.yml@main\n    with: # zizmor: ignore[unpinned-uses]\n      a: b\n    secrets: inherit\n",
        );
        assert_eq!(run(&src, vec![e("secrets-inherit", 5), e("unpinned-uses", 5)]), ["5 secrets-inherit"]);
        let src = call(
            "    uses: o/r/.github/workflows/x.yml@main\n    with: # zizmor: ignore[secrets-inherit]\n      a: b\n    secrets: inherit\n",
        );
        assert_eq!(
            run(&src, vec![e("secrets-inherit", 5), e("unpinned-uses", 5)]),
            ["5 secrets-inherit", "5 unpinned-uses"]
        );
        let src = "on:\n  workflow_run:\n    workflows: [a] # zizmor: ignore[dangerous-triggers]\n    types: [completed]\n  pull_request_target:\njobs:\n  a:\n    runs-on: x\n    steps:\n      - run: echo\n";
        assert!(run(src, vec![e("dangerous-triggers", 2), e("dangerous-triggers", 5)]).is_empty());
        let src = "on: push\njobs:\n  a:\n    runs-on: x # zizmor: ignore[secrets-outside-env]\n    steps:\n      - run: echo ${{ secrets.A }}\n";
        assert!(run(src, vec![e("secrets-outside-env", 6)]).is_empty());
    }
}
