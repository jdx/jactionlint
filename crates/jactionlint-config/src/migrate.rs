//! `jactionlint --migrate-config` (config_migrate.go): rewrites the deprecated keys of a config file into "rules".
//!
//! v2 decodes the file into yaml.v4 nodes, edits them and encodes the whole document again, which also reformats
//! the parts it did not change (blank lines, quotes, indentation). The port edits the text instead: it removes the
//! lines of the deprecated keys and writes the entries of "rules", so the rest of the file stays as it was. The
//! keys it migrates, the entries it writes and their order are those of v2 (see docs/rust-port.md).

use jactionlint_core::gofmt::go_quote;
use jactionlint_yaml::{Kind, Node, NodeRef, Style};

use crate::config::{OptionValue, RuleConfig, parse_config_inner, yaml_error_message};
use crate::construct::Ctor;
use crate::gopath;
use crate::ignores::{ignore_target_end, is_comment_or_blank};
use crate::registry::{DEPRECATED_PROFILE_ALL, DEPRECATED_PROFILE_STRICT};
use crate::rules::{LegacyConfig, decode_legacy};

/// `legacyConfigKeys`: the deprecated keys which the migration rewrites.
pub const LEGACY_CONFIG_KEYS: &[&str] = &[
    "timeout-minutes",
    "require-commit-hash",
    "require-permissions",
    "require-checkout-before-local-action",
    "require-expression-wrapping",
    "check-falsy-ternary",
    "check-workflow-run-names",
    "require-shell",
    "max-run-lines",
];

/// `ruleConfigNode`: the text of a rule in "rules": its level, or a flow mapping with the level and the options.
fn rule_config_text(rc: &RuleConfig) -> String {
    if rc.options.is_empty() {
        return rc.level.as_str().to_string();
    }
    let mut parts = vec![format!("level: {}", rc.level.as_str())];
    for (name, v) in &rc.options {
        let val = match v {
            OptionValue::Int(i) => i.to_string(),
            // strconv.FormatFloat(v, 'f', -1, 64)
            OptionValue::Number(f) => format_float_f(*f),
            OptionValue::Bool(b) => b.to_string(),
            OptionValue::Strings(ss) => format!("[{}]", ss.join(" ")),
            OptionValue::StringMap(m) => {
                format!("map[{}]", m.iter().map(|(k, v)| format!("{k}:{v}")).collect::<Vec<_>>().join(" "))
            }
        };
        parts.push(format!("{name}: {val}"));
    }
    format!("{{{}}}", parts.join(", "))
}

/// `strconv.FormatFloat(f, 'f', -1, 64)`: the shortest decimal which reads back as the float, without an exponent.
fn format_float_f(f: f64) -> String {
    let s = format!("{f}");
    if s.contains(['e', 'E']) { format!("{f:.0}") } else { s }
}

/// The lines of the source with what the migration needs to know about each.
struct Lines<'a> {
    text: Vec<&'a str>,
    /// Whether a scalar which starts on an earlier line goes on on the line (see
    /// [`jactionlint_yaml::scalar_continuation_lines`]): such a line is never a comment or a blank line between two
    /// entries, even when it looks like one (`# text` in a block scalar).
    in_scalar: Vec<bool>,
}

impl Lines<'_> {
    /// Whether the 0-based line is a comment line.
    fn is_comment(&self, i: usize) -> bool {
        !self.in_scalar.get(i).copied().unwrap_or(false) && is_comment_or_blank(self.text[i]).0
    }

    /// Whether the 0-based line is a comment line or a blank line.
    fn is_comment_or_blank(&self, i: usize) -> bool {
        let (c, b) = is_comment_or_blank(self.text[i]);
        !self.in_scalar.get(i).copied().unwrap_or(false) && (c || b)
    }

    /// The 0-based index of the first of the comment lines right above the line (no blank line between), which
    /// yaml.v4 takes as the head comment of the key on the line.
    fn head_comment_start(&self, i: usize) -> usize {
        let mut s = i;
        while s > 0 && self.is_comment(s - 1) {
            s -= 1;
        }
        s
    }
}

/// The text of the scalar node which starts at the 0-based line and column (in characters), after its tag and
/// anchor: the byte offset where it starts in the line, and the 0-based line and the byte offset where it ends. A
/// quoted scalar is followed to its closing quote, through escapes and lines. A literal or folded scalar ends after
/// the indicators of its header (`|-`, `>2-`), on the line of the header: its content, which can only be the one
/// line after the header for the names the migration replaces, is checked here and removed by the caller.
fn scalar_span(lines: &[&str], line: usize, column: usize, v: &Node) -> Option<(usize, usize, usize)> {
    let text = lines.get(line)?;
    let mut start = text.char_indices().nth(column)?.0;
    // the tag and the anchor
    while matches!(text.as_bytes().get(start), Some(b'!' | b'&')) {
        start += text[start..].find([' ', '\t']).unwrap_or(text.len() - start);
        start += text[start..].len() - text[start..].trim_start_matches([' ', '\t']).len();
    }
    let q = match v.style {
        Style::SingleQuoted => b'\'',
        Style::DoubleQuoted => b'"',
        Style::Literal | Style::Folded => {
            if !matches!(text.as_bytes().get(start), Some(b'|' | b'>')) {
                return None;
            }
            let rest = &text[start + 1..];
            let end = start + 1 + rest.len()
                - rest.trim_start_matches(['-', '+', '1', '2', '3', '4', '5', '6', '7', '8', '9']).len();
            let content = lines.get(line + 1)?.trim_end_matches('\r').trim_start_matches(' ');
            return (content == v.value).then_some((start, line, end));
        }
        _ => {
            let end = start + v.value.len();
            return (text.get(start..end) == Some(v.value.as_str())).then_some((start, line, end));
        }
    };
    if text.as_bytes().get(start) != Some(&q) {
        return None;
    }
    let mut i = start + 1;
    for (l, t) in lines.iter().enumerate().skip(line) {
        let b = t.as_bytes();
        while i < b.len() {
            let escape = if q == b'"' { b[i] == b'\\' } else { b[i] == q && b.get(i + 1) == Some(&q) };
            if escape {
                i += 2;
            } else if b[i] == q {
                return Some((start, l, i + 1));
            } else {
                i += 1;
            }
        }
        i = 0;
    }
    None
}

/// Where the text of the last entry of the flow mapping which starts at the 0-based line and column (in characters)
/// ends: the 0-based line and the byte offset in it after its last character, a comma after the entry included. The
/// scan follows the nesting of the brackets and skips quoted scalars and comments, which can hold brackets too.
fn flow_mapping_last_entry_end(lines: &[&str], line: usize, column: usize) -> Option<(usize, usize)> {
    let mut i = lines.get(line)?.char_indices().nth(column)?.0;
    let mut depth = 0usize;
    let mut quote: Option<u8> = None;
    let mut last = None;
    for (l, text) in lines.iter().enumerate().skip(line) {
        let b = text.as_bytes();
        while i < b.len() {
            let c = b[i];
            if let Some(q) = quote {
                if q == b'"' && c == b'\\' {
                    i += 1; // the escaped character
                } else if c == q {
                    if q == b'\'' && b.get(i + 1) == Some(&b'\'') {
                        i += 1; // '' in single quotes
                    } else {
                        quote = None;
                    }
                }
                i += 1;
                last = Some((l, i.min(b.len())));
                continue;
            }
            let after_space = i == 0 || matches!(b[i - 1], b' ' | b'\t');
            match c {
                b' ' | b'\t' | b'\r' => {
                    i += 1;
                    continue;
                }
                b'#' if after_space => break,
                b'"' | b'\'' if after_space || matches!(b[i - 1], b'{' | b'[' | b',' | b':') => quote = Some(c),
                b'{' | b'[' => depth += 1,
                b'}' | b']' => {
                    depth = depth.checked_sub(1)?;
                    if depth == 0 {
                        return last;
                    }
                }
                _ => {}
            }
            i += 1;
            last = Some((l, i));
        }
        i = 0;
    }
    None
}

/// The lines of the source as the YAML parser numbers them, each with the line break which ends it: `\r\n`, `\r`,
/// `\n`, or one of NEL, LS and PS, which libyaml counts as line breaks too (`is_break`). The last line ends with an
/// empty break.
fn split_lines(src: &str) -> Vec<(&str, &str)> {
    let mut out = Vec::new();
    let mut start = 0;
    let mut it = src.char_indices().peekable();
    while let Some((i, c)) = it.next() {
        let len = match c {
            '\r' if it.next_if(|&(_, c)| c == '\n').is_some() => 2,
            '\r' | '\n' | '\u{85}' | '\u{2028}' | '\u{2029}' => c.len_utf8(),
            _ => continue,
        };
        out.push((&src[start..i], &src[i..i + len]));
        start = i + len;
    }
    out.push((&src[start..], ""));
    out
}

/// Whether the line is a marker of the end of the document or of the start of the next one (`---`, `...`).
fn is_document_marker(line: &str) -> bool {
    (line.starts_with("---") || line.starts_with("...")) && matches!(line.as_bytes().get(3), None | Some(b' ' | b'\t'))
}

/// The 0-based line after the last one of the entry of the top-level mapping at the index: its key, its value and
/// what nests in it, up to the key of the next entry. Comments and blank lines at its end are not in it; they go
/// with the next key. Unlike the indentation of the lines, this also takes the end of a flow collection or a quoted
/// scalar which goes back to the column of the key (`timeout-minutes: {` and `}`).
fn pair_end(lines: &Lines, pairs: &[(&Node, &Node)], idx: usize) -> usize {
    let start = pairs[idx].0.line - 1;
    let limit = match pairs.get(idx + 1) {
        // A key which starts before this one is an alias of an earlier anchor (see `profile_value`)
        Some((k, _)) if k.line - 1 > start => k.line - 1,
        Some(_) => return ignore_target_end(&lines.text, start),
        None => (start + 1..lines.text.len()).find(|&j| is_document_marker(lines.text[j])).unwrap_or(lines.text.len()),
    };
    let mut end = limit.min(lines.text.len());
    // A line of a scalar which looks like a comment (`# text` in a block scalar) is the end of the entry
    while end > start + 1 && lines.is_comment_or_blank(end - 1) {
        end -= 1;
    }
    end
}

/// The comment at the end of the line, from the byte offset on, outside quoted scalars: the text from its `#`.
fn line_comment(line: &str, from: usize) -> Option<&str> {
    let b = line.as_bytes();
    let mut quote: Option<u8> = None;
    let mut i = from;
    while i < b.len() {
        let c = b[i];
        match quote {
            Some(q) => {
                if q == b'"' && c == b'\\' {
                    i += 1;
                } else if c == q {
                    quote = None;
                }
            }
            None => match c {
                b'#' if i == 0 || matches!(b[i - 1], b' ' | b'\t') => return Some(&line[i..]),
                b'"' | b'\'' => quote = Some(c),
                _ => {}
            },
        }
        i += 1;
    }
    None
}

/// For each key of the top-level mapping, whether it is an alias (`*k : true`). The tree of the port has the node
/// of the anchor in place of an alias, so the line of such a key is the one of its anchor, elsewhere in the file.
/// yaml.v4 keeps the alias, whose value is the name of the anchor, so v2 neither removes it nor takes it for "rules"
/// or "profile". An alias is the same node as its anchor, which comes first in the file: a key is an alias when its
/// node was seen before it.
fn alias_keys(pairs: &[(&Node, &Node)]) -> Vec<bool> {
    use std::collections::HashSet;
    fn visit(n: &Node, seen: &mut HashSet<*const Node>) {
        // The nodes of an alias were all seen with its anchor
        if !n.anchor.is_empty() && !seen.insert(n as *const Node) {
            return;
        }
        for c in &n.content {
            visit(c, seen);
        }
    }
    let mut seen = HashSet::new();
    pairs
        .iter()
        .map(|(k, v)| {
            let alias = !k.anchor.is_empty() && seen.contains(&(*k as *const Node));
            visit(k, &mut seen);
            visit(v, &mut seen);
            alias
        })
        .collect()
}

/// `MigrateConfig`: the content of a config file with its deprecated keys rewritten into "rules", and the keys which
/// were migrated. The content is the input and the list is empty when there is nothing to migrate.
pub fn migrate_config(input: &str) -> Result<(String, Vec<String>), String> {
    parse_config_inner(input.as_bytes())?;
    // The reader of yaml.v4 skips a byte order mark at the start, and the migrated config which v2 encodes has none.
    // A second mark is dropped too, as `load` drops it ("A second byte order mark" in docs/rust-port.md): the lines
    // which are edited must be the text whose columns the nodes count. A third is part of a key, which the parse
    // above has refused.
    let src = input.strip_prefix('\u{feff}').unwrap_or(input);
    let src = src.strip_prefix('\u{feff}').unwrap_or(src);
    let doc = jactionlint_yaml::load(src).map_err(|e| yaml_error_message(&e).replace('\n', " "))?;
    let Some(top) = doc.root.content.first().filter(|n| n.kind == Kind::Mapping) else {
        return Ok((input.to_string(), Vec::new()));
    };
    let mut legacy = LegacyConfig::default();
    let mut ctor = Ctor::for_document(&doc.root);
    decode_legacy(&mut ctor, top, &mut legacy);
    ctor.result().map_err(|e| e.replace('\n', " "))?;
    let entries = legacy.entries()?;

    let pairs: Vec<(&Node, &Node)> = top.content.chunks(2).filter(|p| p.len() == 2).map(|p| (&*p[0], &*p[1])).collect();
    let alias_keys = alias_keys(&pairs);
    // An alias ("profile: *p") is an alias node in yaml.v4, which v2 does not migrate; the tree of the port has the
    // node of its anchor there, which starts before the key
    let profile_value = pairs.iter().zip(&alias_keys).find_map(|((k, v), alias)| {
        (!alias
            && k.value == "profile"
            && v.kind == Kind::Scalar
            && (v.line, v.column) > (k.line, k.column)
            && (v.value == DEPRECATED_PROFILE_STRICT || v.value == DEPRECATED_PROFILE_ALL))
            .then_some(*v)
    });
    if entries.is_empty() && profile_value.is_none() {
        return Ok((input.to_string(), Vec::new()));
    }
    if top.style == Style::Flow {
        return Err("could not migrate the config: write its top-level mapping in block style".to_string());
    }
    // The text of such a key is not where its node says, so the lines around it cannot be edited
    if let Some(((k, _), _)) = pairs.iter().zip(&alias_keys).find(|(_, alias)| **alias) {
        return Err(format!(
            "could not migrate the config: the top-level key *{} is an alias; write the key in place of the alias",
            k.anchor
        ));
    }

    let split = split_lines(src);
    let lines: Vec<&str> = split.iter().map(|(l, _)| *l).collect();
    let in_scalar = jactionlint_yaml::scalar_continuation_lines(src);
    if in_scalar.len() != lines.len() {
        return Err("could not migrate the config: its lines do not match its YAML".to_string());
    }
    let ls = Lines { text: lines.clone(), in_scalar };
    // The line break of the lines the migration writes: the first `\n`, `\r\n` or `\r` of the file
    let nl = split.iter().map(|(_, b)| *b).find(|b| matches!(*b, "\n" | "\r\n" | "\r")).unwrap_or("\n");
    // The line numbers of the parser must index the lines
    let in_range = |n: &Node| n.line >= 1 && lines.get(n.line - 1).is_some_and(|l| l.chars().count() >= n.column);
    if !pairs.iter().all(|(k, _)| in_range(k)) {
        return Err("could not migrate the config: its lines do not match its YAML".to_string());
    }
    // The column of the keys of the top-level mapping
    let top_indent = " ".repeat(pairs.first().map_or(0, |(k, _)| k.column - 1));
    // What happens to each line: kept, dropped, or replaced
    let mut out: Vec<Option<String>> = lines.iter().map(|l| Some(l.to_string())).collect();
    let mut inserts: Vec<(usize, Vec<String>)> = Vec::new(); // lines to insert before the 0-based line

    if let Some(v) = profile_value {
        let l = v.line - 1;
        let Some((start, end_line, end)) = scalar_span(&lines, l, v.column - 1, v) else {
            return Err("could not migrate the config: \"profile\" is not a value it can edit".to_string());
        };
        out[l] = Some(format!("{}pedantic{}", &lines[l][..start], &lines[end_line][end..]));
        // The content of a block scalar is the line after its header
        let last = if matches!(v.style, Style::Literal | Style::Folded) { end_line + 1 } else { end_line };
        for o in out.iter_mut().take(last + 1).skip(l + 1) {
            *o = None;
        }
    }

    // Remove the deprecated keys and the comments right above them
    let mut migrated: Vec<String> = Vec::new();
    let mut insert_at: Option<usize> = None;
    let mut comment: Vec<String> = Vec::new();
    for (idx, (k, _)) in pairs.iter().enumerate() {
        if !LEGACY_CONFIG_KEYS.contains(&k.value.as_str()) {
            continue;
        }
        let l = k.line - 1;
        let hc = ls.head_comment_start(l);
        if insert_at.is_none() {
            insert_at = Some(hc);
        }
        for (i, c) in lines.iter().enumerate().take(l).skip(hc) {
            comment.push(c.trim_start().to_string());
            out[i] = None;
        }
        for o in out.iter_mut().take(pair_end(&ls, &pairs, idx)).skip(l) {
            *o = None;
        }
        migrated.push(k.value.clone());
    }

    let rules_idx = pairs.iter().position(|(k, _)| k.value == "rules");
    let rules = rules_idx.map(|i| pairs[i]);
    let existing: Vec<String> = match rules {
        Some((_, v)) if v.kind == Kind::Mapping => {
            v.content.chunks(2).filter(|p| p.len() == 2).map(|p| p[0].value.clone()).collect()
        }
        _ => Vec::new(),
    };
    let mut new_entries: Vec<String> = Vec::new();
    let mut seen = existing.clone();
    for e in &entries {
        if seen.iter().any(|r| r == e.rule) {
            continue;
        }
        seen.push(e.rule.to_string());
        new_entries.push(format!("{}: {}", e.rule, rule_config_text(&e.rc)));
    }

    match rules {
        None if !entries.is_empty() => {
            let at = insert_at.unwrap_or(lines.len());
            let mut block: Vec<String> = comment.iter().map(|c| format!("{top_indent}{c}")).collect();
            block.push(format!("{top_indent}rules:"));
            block.extend(new_entries.iter().map(|e| format!("{top_indent}  {e}")));
            inserts.push((at, block));
        }
        None => {}
        Some((k, v)) => {
            let kl = k.line - 1;
            let empty = v.kind != Kind::Mapping || v.content.is_empty();
            // An alias ("rules: *r") is an alias node in yaml.v4, which v2 replaces with a mapping of the new entries
            // alone, dropping the rules of the anchor. The tree of the port has the node of its anchor there, which
            // starts before the key; its text is not under the key, so the port does not edit it.
            let alias = (v.line, v.column) < (k.line, k.column);
            if new_entries.is_empty() {
                // Every rule is in "rules" already: the mapping stays as it is. The comments of the removed keys go
                // above the first key of a block mapping, as in v2, and above "rules" otherwise.
                let first = v
                    .content
                    .first()
                    .filter(|f| v.kind == Kind::Mapping && v.style != Style::Flow && !alias && f.line > k.line);
                let (at, indent) = match first {
                    Some(f) => (ls.head_comment_start(f.line - 1), " ".repeat(f.column - 1)),
                    None => (ls.head_comment_start(kl), top_indent.clone()),
                };
                if !comment.is_empty() {
                    inserts.push((at, comment.iter().map(|c| format!("{indent}{c}")).collect()));
                }
            } else if alias && !empty {
                return Err("could not migrate the config: \"rules\" is an alias of a mapping; write the mapping in \
                            place of the alias"
                    .to_string());
            } else if v.kind == Kind::Mapping && v.style == Style::Flow && !v.content.is_empty() {
                // A flow mapping: the entries go after its last one, before its closing brace
                let Some((l, at)) = flow_mapping_last_entry_end(&lines, v.line - 1, v.column - 1) else {
                    return Err("could not migrate the config: \"rules\" is not a mapping it can edit".to_string());
                };
                let line = out[l].clone().unwrap_or_default();
                let sep = if line[..at].ends_with(',') { " " } else { ", " };
                out[l] = Some(format!("{}{sep}{}{}", &line[..at], new_entries.join(", "), &line[at..]));
                if !comment.is_empty() {
                    inserts.push((ls.head_comment_start(kl), comment.clone()));
                }
            } else if empty {
                // "rules:", "rules: {}" or another value which is not a mapping: it becomes a block mapping
                // The key ends at the colon before its value; a comment after the value stays
                let line = lines[kl];
                let value_start = line.char_indices().nth(v.column - 1).map_or(line.len(), |(i, _)| i);
                let colon = if v.line == k.line { line[..value_start].rfind(':') } else { None };
                let colon = colon.unwrap_or_else(|| line.find(':').unwrap_or(line.len()));
                let trailing = if alias {
                    // "rules: *r # c": the comment after the alias
                    line_comment(line, colon + 1)
                } else if v.line == k.line {
                    line_comment(line, value_start)
                } else {
                    None
                };
                out[kl] = Some(match trailing {
                    Some(c) => format!("{}: {c}", &line[..colon]),
                    None => format!("{}:", &line[..colon]),
                });
                let end = pair_end(&ls, &pairs, rules_idx.unwrap_or_default());
                for (i, o) in out.iter_mut().enumerate().take(end).skip(kl + 1) {
                    if !ls.is_comment_or_blank(i) {
                        *o = None;
                    }
                }
                let indent = " ".repeat(lines[kl].len() - lines[kl].trim_start().len() + 2);
                let mut block: Vec<String> = comment.iter().map(|c| format!("{indent}{c}")).collect();
                block.extend(new_entries.iter().map(|e| format!("{indent}{e}")));
                inserts.push((kl + 1, block));
            } else {
                // A block mapping: the entries go after its last one, at the column of its keys
                let first = &v.content[0];
                // A first key which is an alias ("*k : warn") is the node of its anchor, elsewhere in the file
                if first.line <= k.line {
                    return Err("could not migrate the config: the first key of \"rules\" is an alias; write the \
                                rule ID in place of the alias"
                        .to_string());
                }
                let indent = " ".repeat(first.column - 1);
                let end = pair_end(&ls, &pairs, rules_idx.unwrap_or_default());
                inserts.push((end, new_entries.iter().map(|e| format!("{indent}{e}")).collect()));
                if !comment.is_empty() {
                    let fl = first.line - 1;
                    inserts.push((ls.head_comment_start(fl), comment.iter().map(|c| format!("{indent}{c}")).collect()));
                }
            }
        }
    }
    if profile_value.is_some() {
        migrated.push("profile".to_string());
    }

    // Blank lines between two removed keys go with them
    for i in 0..lines.len() {
        if out[i].is_none() || !lines[i].trim().is_empty() {
            continue;
        }
        let prev = (0..i).rev().find(|&j| !lines[j].trim().is_empty());
        let next = (i + 1..lines.len()).find(|&j| !lines[j].trim().is_empty());
        if let (Some(p), Some(n)) = (prev, next)
            && out[p].is_none()
            && out[n].is_none()
        {
            out[i] = None;
        }
    }

    inserts.sort_by_key(|(at, _)| *at);
    // Each line with its line break; the lines the migration writes end with the one of the file
    let mut result: Vec<(String, &str)> = Vec::new();
    let mut ins = inserts.into_iter().peekable();
    for (i, l) in out.into_iter().enumerate() {
        while let Some((_, block)) = ins.next_if(|(at, _)| *at == i) {
            result.extend(block.into_iter().map(|l| (l, nl)));
        }
        if let Some(l) = l {
            result.push((l, split[i].1));
        }
    }
    // After the last line; before the empty one after the last line break
    let ends_with_break = split.len() > 1 && lines.last() == Some(&"");
    let last = if ends_with_break { result.pop() } else { None };
    for (_, block) in ins {
        result.extend(block.into_iter().map(|l| (l, nl)));
    }
    result.extend(last);
    let n = result.len();
    let mut text = String::with_capacity(src.len());
    for (i, (l, b)) in result.iter().enumerate() {
        text.push_str(l);
        if i + 1 < n {
            text.push_str(if b.is_empty() { nl } else { b });
        }
    }
    parse_config_inner(text.as_bytes()).map_err(|e| format!("the migrated config is invalid: {e}"))?;
    let after = jactionlint_yaml::load(&text)
        .map_err(|e| format!("the migrated config is invalid: {}", yaml_error_message(&e).replace('\n', " ")))?;
    keeps_the_rest(top, &after.root, profile_value.is_some())?;
    Ok((text, migrated))
}

/// Whether two nodes have the same content: kind, tag, value, anchors and children. Their positions and styles, and
/// the comments around them, may differ.
fn same_content(a: &Node, b: &Node) -> bool {
    a.kind == b.kind
        && a.tag == b.tag
        && a.value == b.value
        && a.anchor == b.anchor
        && a.alias == b.alias
        && a.content.len() == b.content.len()
        && a.content.iter().zip(&b.content).all(|(x, y)| same_content(x, y))
}

/// Checks that the migrated document has what the migration does not change, as it was: the top-level entries other
/// than the deprecated keys, "rules" and a migrated "profile", in their order, and the entries which "rules" had,
/// before the new ones. The text is edited by lines, so this guards against a shape whose lines it misreads.
fn keeps_the_rest(before: &Node, after: &Node, profile: bool) -> Result<(), String> {
    let changed = |what: &str| {
        Err(format!("could not migrate the config: editing its text would change {what}; migrate it by hand"))
    };
    let Some(after) = after.content.first().filter(|n| n.kind == Kind::Mapping) else {
        return changed("its top-level mapping");
    };
    let pairs = |n: &Node| -> Vec<(NodeRef, NodeRef)> {
        n.content.chunks(2).filter(|p| p.len() == 2).map(|p| (p[0].clone(), p[1].clone())).collect()
    };
    let (b, a) = (pairs(before), pairs(after));
    let kept = |p: &&(NodeRef, NodeRef)| {
        let k = p.0.value.as_str();
        !LEGACY_CONFIG_KEYS.contains(&k) && k != "rules" && !(profile && k == "profile")
    };
    let (kb, ka): (Vec<_>, Vec<_>) = (b.iter().filter(kept).collect(), a.iter().filter(kept).collect());
    if kb.len() != ka.len() {
        return changed("its top-level keys");
    }
    for (x, y) in kb.iter().zip(&ka) {
        if !same_content(&x.0, &y.0) || !same_content(&x.1, &y.1) {
            return changed(&format!("the value of {}", go_quote(&x.0.value)));
        }
    }
    let rules = |ps: &[(NodeRef, NodeRef)]| ps.iter().find(|(k, _)| k.value == "rules").map(|(_, v)| v.clone());
    if let Some(rb) = rules(&b) {
        let ra = rules(&a);
        let (eb, ea) = (pairs(&rb), ra.as_deref().map(pairs).unwrap_or_default());
        if rb.kind == Kind::Mapping
            && (ea.len() < eb.len()
                || !eb.iter().zip(&ea).all(|(x, y)| same_content(&x.0, &y.0) && same_content(&x.1, &y.1)))
        {
            return changed("the entries of \"rules\"");
        }
    }
    Ok(())
}

/// `MigrateConfigFile`: migrates the config file in place. The file is not written when nothing was migrated.
pub fn migrate_config_file(path: &str) -> Result<Vec<String>, String> {
    let b =
        gopath::read_file(path).map_err(|(_, msg)| format!("could not read config file {}: {msg}", go_quote(path)))?;
    // v2 parses the file first: bytes which do not decode in what yaml.v4 reads of it are its error, with v2's message
    parse_config_inner(&b).map_err(|e| format!("could not migrate config file {}: {e}", go_quote(path)))?;
    // The port keeps the rest of the file as it is, so the bytes after the first document must decode too; v2 writes
    // the first document alone. A file with a byte order mark, which can be UTF-16, is decoded as the YAML reader
    // does, and written in UTF-8 without one, as v2 writes it.
    let src = jactionlint_yaml::decode(&b).map_err(|e| {
        format!(
            "could not migrate config file {}: the text after its first YAML document cannot be kept as it is: {}",
            go_quote(path),
            yaml_error_message(&e).replace('\n', " ")
        )
    })?;
    let (out, migrated) =
        migrate_config(&src).map_err(|e| format!("could not migrate config file {}: {e}", go_quote(path)))?;
    if migrated.is_empty() {
        return Ok(Vec::new());
    }
    std::fs::write(path, out).map_err(|e| {
        format!("could not write config file {}: {}", go_quote(path), gopath::path_error("open", path, &e))
    })?;
    Ok(migrated)
}

/// The line `Linter.MigrateConfig` prints after migrating the file.
pub fn migrate_config_message(path: &str, migrated: &[String]) -> String {
    if migrated.is_empty() {
        format!("Config file {} has no deprecated key. Nothing was changed\n", go_quote(path))
    } else {
        format!(
            "Config file {} was migrated. Replaced the deprecated keys with \"rules\": {}\n",
            go_quote(path),
            migrated.join(", ")
        )
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::config::parse_config;
    use crate::registry::rules;

    const IN: &str = "# Labels of my runners
self-hosted-runner:
  labels: [mine] # keep

# Pin everything
require-commit-hash: true

# Keep the shell explicit
require-shell: true
check-falsy-ternary: false
max-run-lines: 30
timeout-minutes:
  required: true
  max: 45.5
paths:
  a.yaml:
    ignore: [x]
";

    #[test]
    fn migrate() {
        let (out, migrated) = migrate_config(IN).unwrap();
        assert_eq!(
            migrated,
            ["require-commit-hash", "require-shell", "check-falsy-ternary", "max-run-lines", "timeout-minutes"]
        );
        // the entries and their order are v2's
        assert_eq!(
            out,
            "# Labels of my runners
self-hosted-runner:
  labels: [mine] # keep

# Pin everything
# Keep the shell explicit
rules:
  unpinned-uses: error
  unsound-ternary: off
  require-shell: error
  max-run-lines: {level: error, max: 30}
  missing-timeout: error
  timeout-too-long: {level: error, max: 45.5}
paths:
  a.yaml:
    ignore: [x]
"
        );
        for key in LEGACY_CONFIG_KEYS {
            assert!(!out.lines().any(|l| l.starts_with(&format!("{key}:"))), "{key}");
        }
        let before = parse_config(IN.as_bytes()).unwrap();
        let after = parse_config(out.as_bytes()).unwrap();
        assert!(after.deprecations.is_empty());
        for r in rules() {
            assert_eq!(before.rule_level(r.id), after.rule_level(r.id), "{}", r.id);
        }
        for (id, opt) in [("max-run-lines", "max"), ("timeout-too-long", "max")] {
            assert_eq!(before.rule_option(id, opt), after.rule_option(id, opt));
        }
        assert_eq!(before.self_hosted_runner.labels, after.self_hosted_runner.labels);
        let (again, migrated) = migrate_config(&out).unwrap();
        assert!(migrated.is_empty());
        assert_eq!(again, out);
    }

    #[test]
    fn places_rules_where_the_first_key_was() {
        let (out, _) = migrate_config("config-variables: [A]\nrequire-shell: true\nconfig-secrets: [B]\n").unwrap();
        assert_eq!(out, "config-variables: [A]\nrules:\n  require-shell: error\nconfig-secrets: [B]\n");
    }

    #[test]
    fn merges_into_existing_rules() {
        let src =
            "rules:\n  unpinned-uses: warn\n  require-shell: info\nrequire-shell: true\nrequire-permissions: true\n";
        let (out, migrated) = migrate_config(src).unwrap();
        assert_eq!(migrated.len(), 2);
        assert_eq!(out, "rules:\n  unpinned-uses: warn\n  require-shell: info\n  missing-permissions: error\n");
        let c = parse_config(out.as_bytes()).unwrap();
        use jactionlint_core::Severity;
        assert_eq!(c.rule_level("require-shell"), Severity::Info);
        assert_eq!(c.rule_level("missing-permissions"), Severity::Error);
        assert_eq!(c.rule_level("unpinned-uses"), Severity::Warn);

        let (out, _) = migrate_config("rules: {unpinned-uses: warn}\nrequire-shell: true\n").unwrap();
        assert_eq!(out, "rules: {unpinned-uses: warn, require-shell: error}\n");
        let (out, _) = migrate_config("rules:\nrequire-shell: true\n").unwrap();
        assert_eq!(out, "rules:\n  require-shell: error\n");
        let (out, _) = migrate_config("rules: {}\n# shell\nrequire-shell: true\n").unwrap();
        assert_eq!(out, "rules:\n  # shell\n  require-shell: error\n");
    }

    #[test]
    fn rules_at_the_end_of_a_file_without_a_newline() {
        let (out, _) = migrate_config("require-shell: true\nrules:\n  unpinned-uses: warn").unwrap();
        assert_eq!(out, "rules:\n  unpinned-uses: warn\n  require-shell: error");
        // the same as with the newline
        for src in [
            "rules:\n  unpinned-uses: warn\nrequire-shell: true\n",
            "# c\nrequire-shell: true\nrules:\n  unpinned-uses: warn\n  max-run-lines: {max: 3}\n",
            "require-shell: true\nrules:\n",
            "require-shell: true\nrules: {unpinned-uses: off}\n",
            "require-shell: true\n",
        ] {
            let (want, _) = migrate_config(src).unwrap();
            let (out, _) = migrate_config(src.trim_end_matches('\n')).unwrap();
            assert_eq!(out, want.trim_end_matches('\n'), "{src:?}");
        }
    }

    #[test]
    fn flow_rules_with_a_comment() {
        let (out, _) = migrate_config("rules: {unpinned-uses: warn} # explanation }\nrequire-shell: true\n").unwrap();
        assert_eq!(out, "rules: {unpinned-uses: warn, require-shell: error} # explanation }\n");
        let (out, _) = migrate_config(
            "rules: {\"unpinned-uses\": {level: warn}, # {\n  'missing-timeout': off,\n} # }\nrequire-shell: true\n",
        )
        .unwrap();
        assert_eq!(
            out,
            "rules: {\"unpinned-uses\": {level: warn}, # {\n  'missing-timeout': off, require-shell: error\n} # }\n"
        );
    }

    /// v2 encodes the document again, so the keys of a top-level mapping which is indented are taken
    #[test]
    fn indented_top_level_mapping() {
        for (src, want) in [
            (
                "  require-shell: true\n  paths:\n    a.yaml:\n      ignore: [x]\n",
                "  rules:\n    require-shell: error\n  paths:\n    a.yaml:\n      ignore: [x]\n",
            ),
            ("  # c\n  require-shell: true\n  paths: {}\n", "  # c\n  rules:\n    require-shell: error\n  paths: {}\n"),
            (
                "  require-shell: true\n  rules:\n    unpinned-uses: warn\n",
                "  rules:\n    unpinned-uses: warn\n    require-shell: error\n",
            ),
        ] {
            let (out, migrated) = migrate_config(src).unwrap_or_else(|e| panic!("{src:?}: {e}"));
            assert_eq!(migrated, ["require-shell"], "{src:?}");
            assert_eq!(out, want, "{src:?}");
        }
    }

    /// A flow collection whose closing bracket is at the column of its key belongs to the key
    #[test]
    fn flow_values_which_end_at_the_column_of_their_key() {
        for (src, want) in [
            (
                "require-shell: true\ntimeout-minutes: {\n  required: true,\n  max: 45\n}\npaths: {}\n",
                "rules:\n  require-shell: error\n  missing-timeout: error\n  timeout-too-long: {level: error, max: 45}\npaths: {}\n",
            ),
            (
                "timeout-minutes: {required: true,\n  max: 45\n}\n# end\n",
                "rules:\n  missing-timeout: error\n  timeout-too-long: {level: error, max: 45}\n# end\n",
            ),
            (
                "require-shell: true\nconfig-variables: [\n  A\n]\n",
                "rules:\n  require-shell: error\nconfig-variables: [\n  A\n]\n",
            ),
            ("rules: {\n}\nrequire-shell: true\n", "rules:\n  require-shell: error\n"),
            (
                "rules:\n  unpinned-uses: {\n    level: warn\n}\nrequire-shell: true\n",
                "rules:\n  unpinned-uses: {\n    level: warn\n}\n  require-shell: error\n",
            ),
        ] {
            let (out, _) = migrate_config(src).unwrap_or_else(|e| panic!("{src:?}: {e}"));
            assert_eq!(out, want, "{src:?}");
        }
    }

    /// The parser counts a lone `\r` as a line break too
    #[test]
    fn line_breaks() {
        for (src, want) in [
            ("require-shell: true\rpaths: {}\r", "rules:\r  require-shell: error\rpaths: {}\r"),
            (
                "# head\rrequire-shell: true\r\r# c\rtimeout-minutes:\r  max: 3\r",
                "# head\r# c\rrules:\r  require-shell: error\r  timeout-too-long: {level: error, max: 3}\r",
            ),
            (
                "require-shell: true\r\nrules:\r\n  unpinned-uses: warn\r\n",
                "rules:\r\n  unpinned-uses: warn\r\n  require-shell: error\r\n",
            ),
            ("rules: {}\r\nrequire-shell: true", "rules:\r\n  require-shell: error"),
        ] {
            let (out, _) = migrate_config(src).unwrap_or_else(|e| panic!("{src:?}: {e}"));
            assert_eq!(out, want, "{src:?}");
        }
    }

    /// NEL, LS and PS are line breaks for libyaml, also in a quoted scalar, which keeps them as they are written
    #[test]
    fn unicode_line_breaks() {
        for lb in ["\u{85}", "\u{2028}", "\u{2029}"] {
            let src = format!("self-hosted-runner:\n  labels: [\"x{lb}  y\"]\nrequire-shell: true\n");
            let (out, migrated) = migrate_config(&src).unwrap_or_else(|e| panic!("{src:?}: {e}"));
            assert_eq!(migrated, ["require-shell"], "{src:?}");
            assert_eq!(
                out,
                format!("self-hosted-runner:\n  labels: [\"x{lb}  y\"]\nrules:\n  require-shell: error\n"),
                "{src:?}"
            );
        }
        // The lines the migration writes end with `\n`, as in v2
        let (out, _) = migrate_config("# a\u{85}require-shell: true\u{85}").unwrap();
        assert_eq!(out, "# a\nrules:\n  require-shell: error\n");
    }

    #[test]
    fn empty_rules_keep_their_comment() {
        for (src, want) in [
            (
                "rules: {} # keep this explanation\nrequire-shell: true\n",
                "rules: # keep this explanation\n  require-shell: error\n",
            ),
            ("rules: ~ # why\nrequire-shell: true\n", "rules: # why\n  require-shell: error\n"),
            ("rules: # why\nrequire-shell: true\n", "rules: # why\n  require-shell: error\n"),
        ] {
            let (out, _) = migrate_config(src).unwrap_or_else(|e| panic!("{src:?}: {e}"));
            assert_eq!(out, want, "{src:?}");
        }
    }

    #[test]
    fn flow_mapping_end() {
        let end = |src: &str| {
            let lines: Vec<&str> = src.split('\n').collect();
            flow_mapping_last_entry_end(&lines, 0, 7)
        };
        assert_eq!(end("rules: {a: b} # }"), Some((0, 12)));
        assert_eq!(end("rules: {a: b }"), Some((0, 12)));
        assert_eq!(end("rules: {a: b, }"), Some((0, 13)));
        assert_eq!(end("rules: {\"a}\\\"\": b, 'c}''d': [e, f]} # }"), Some((0, 34)));
        assert_eq!(end("rules: {a#b: c}"), Some((0, 14)));
        assert_eq!(end("rules: {a: \"b\n  }\"\n  } # }"), Some((1, 4)));
        assert_eq!(end("rules: {a: b # }\n}"), Some((0, 12)));
        assert_eq!(end("rules: {a: b # }"), None);
        assert_eq!(end("rules: {a: 'b}"), None);
    }

    #[test]
    fn profile() {
        let (out, migrated) = migrate_config("profile: strict # x\nrules:\n  \"unpinned-uses\": warn\n").unwrap();
        assert_eq!(migrated, ["profile"]);
        assert_eq!(out, "profile: pedantic # x\nrules:\n  \"unpinned-uses\": warn\n");
        let (out, _) = migrate_config("profile: 'all'\n").unwrap();
        assert_eq!(out, "profile: pedantic\n");
        for src in [
            "profile: \"a\\x6cl\" # x\n",
            "profile: 'strict' # x\n",
            "profile: \"stri\\u0063t\" # x\n",
            "profile: !!str \"a\\x6cl\" # x\n",
            "profile: &p \"al\\\n  l\" # x\n",
            "profile: \"st\\\n  rict\" # x\n",
        ] {
            let (out, migrated) = migrate_config(src).unwrap_or_else(|e| panic!("{src:?}: {e}"));
            assert_eq!(migrated, ["profile"], "{src:?}");
            let want = src.split_once('"').or_else(|| src.split_once('\'')).unwrap().0;
            assert_eq!(out, format!("{want}pedantic # x\n"), "{src:?}");
        }
    }

    /// v2 migrates a literal or folded profile ("profile: |-" and the name on the next line) to a plain one
    #[test]
    fn block_profile() {
        for (src, want) in [
            ("profile: |-\n  strict\n", "profile: pedantic\n"),
            (
                "profile: >-\n  all\nrules:\n  require-shell: warn\n",
                "profile: pedantic\nrules:\n  require-shell: warn\n",
            ),
            ("profile: |- # hi\n  strict\n\n", "profile: pedantic # hi\n\n"),
            ("profile: &a |-\n  strict\n", "profile: &a pedantic\n"),
            ("profile: >2-\n  all\n", "profile: pedantic\n"),
            ("profile: |-\r\n  strict\r\n", "profile: pedantic\r\n"),
        ] {
            let (out, migrated) = migrate_config(src).unwrap();
            assert_eq!(migrated, ["profile"], "{src:?}");
            assert_eq!(out, want, "{src:?}");
        }
    }

    /// "profile: *p" is not migrated, as in v2, and the anchor's value is left as it is
    #[test]
    fn aliased_profile() {
        let src = "config-variables: [&p all]\nprofile: *p\n";
        assert_eq!(migrate_config(src).unwrap(), (src.to_string(), Vec::new()));
        let (out, migrated) = migrate_config("config-variables: [&p all]\nprofile: *p\nrequire-shell: true\n").unwrap();
        assert_eq!(migrated, ["require-shell"]);
        assert_eq!(out, "config-variables: [&p all]\nprofile: *p\nrules:\n  require-shell: error\n");
        // Nor is a key which is an alias of "profile": yaml.v4 keeps the alias, which v2 does not take for "profile"
        let src = "config-variables: [&p profile]\n*p : strict\n";
        assert_eq!(migrate_config(src).unwrap(), (src.to_string(), Vec::new()));
    }

    /// A top-level key which is an alias ("*k : true") is the node of its anchor in the tree of the port, whose line
    /// is elsewhere in the file: the migration would remove or edit the lines of the anchor. It is refused.
    #[test]
    fn aliased_top_level_keys() {
        for src in [
            // a deprecated key: its lines are not those of the anchor
            "paths:\n  a/**: {ignore: [&k require-shell]}\n*k : true\n",
            // the key after a deprecated one: where the deprecated one ends is not known
            "paths:\n  a/**: {ignore: [&k self-hosted-runner]}\ntimeout-minutes: {\n  max: 45\n}\n*k : {}\n",
            // "rules": the entries would go after the anchor
            "paths:\n  a/**: {ignore: [&r rules]}\nrequire-shell: true\n*r :\n  unpinned-uses: warn\n",
        ] {
            let e = match migrate_config(src) {
                Err(e) => e,
                Ok(r) => panic!("{src:?}: {r:?}"),
            };
            assert!(e.contains("is an alias; write the key in place of the alias"), "{src:?}: {e}");
        }
        // A key with an anchor is not an alias
        let (out, migrated) = migrate_config("&k paths: {}\nrequire-shell: true\n").unwrap();
        assert_eq!(migrated, ["require-shell"]);
        assert_eq!(out, "&k paths: {}\nrules:\n  require-shell: error\n");
    }

    /// "rules: *r" is an alias node in yaml.v4; the tree of the port has the node of the anchor there, whose text is
    /// elsewhere in the file. The alias is replaced, never the anchor, and an alias the port cannot edit is refused.
    #[test]
    fn aliased_rules() {
        // An alias of an empty mapping becomes a mapping of the entries, as in v2; the anchor stays
        let src = "paths:\n  a/**: &r {}\nrules: *r # c\nrequire-shell: true\n";
        let (out, migrated) = migrate_config(src).unwrap();
        assert_eq!(migrated, ["require-shell"]);
        assert_eq!(out, "paths:\n  a/**: &r {}\nrules: # c\n  require-shell: error\n");
        // Nothing to add to it: it is left as it is
        let src = "paths:\n  a/**: &r {}\nrules: *r # c\nprofile: strict\n";
        assert_eq!(migrate_config(src).unwrap().0, "paths:\n  a/**: &r {}\nrules: *r # c\nprofile: pedantic\n");
        // A key which is an alias is the node of its anchor: the entries are not written at its column
        let src = "paths:\n  a/**: {ignore: [&k unpinned-uses]}\nrules:\n  *k : warn\nrequire-shell: true\n";
        let e = migrate_config(src).unwrap_err();
        assert!(e.contains("the first key of \"rules\" is an alias"), "{e}");
        let src = "paths:\n  a/**: {ignore: [&k unpinned-uses]}\nrules: {*k : warn}\nrequire-shell: true\n";
        assert_eq!(
            migrate_config(src).unwrap().0,
            "paths:\n  a/**: {ignore: [&k unpinned-uses]}\nrules: {*k : warn, require-shell: error}\n"
        );
    }

    /// When every rule of the deprecated keys is in "rules" already, or only the profile is migrated, "rules" is not
    /// edited
    #[test]
    fn rules_without_new_entries() {
        for (src, want) in [
            ("profile: strict\nrules: {unpinned-uses: warn}\n", "profile: pedantic\nrules: {unpinned-uses: warn}\n"),
            ("profile: strict\nrules: {unpinned-uses: warn,}\n", "profile: pedantic\nrules: {unpinned-uses: warn,}\n"),
            ("profile: strict\nrules: {} # c\n", "profile: pedantic\nrules: {} # c\n"),
            ("profile: strict\nrules:\n", "profile: pedantic\nrules:\n"),
            ("rules: {require-shell: warn}\nrequire-shell: true\n", "rules: {require-shell: warn}\n"),
            ("rules: {require-shell: warn}\n# c\nrequire-shell: true\n", "# c\nrules: {require-shell: warn}\n"),
            ("rules:\n  require-shell: warn\n# c\nrequire-shell: true\n", "rules:\n  # c\n  require-shell: warn\n"),
            (
                "  rules: {require-shell: warn}\n  # c\n  require-shell: true\n",
                "  # c\n  rules: {require-shell: warn}\n",
            ),
        ] {
            let (out, migrated) = migrate_config(src).unwrap_or_else(|e| panic!("{src:?}: {e}"));
            assert_eq!(migrated.len(), 1, "{src:?}");
            assert_eq!(out, want, "{src:?}");
        }
    }

    /// The values of the scalars of the document which span lines, in order
    fn multiline_scalars(src: &str) -> Vec<String> {
        fn walk(n: &Node, out: &mut Vec<String>) {
            if n.kind == Kind::Scalar && n.value.contains('\n') {
                out.push(n.value.clone());
            }
            for c in &n.content {
                walk(c, out);
            }
        }
        let mut out = Vec::new();
        walk(&jactionlint_yaml::load(src).unwrap().root, &mut out);
        out
    }

    /// A line of a scalar which looks like a comment stays in its scalar: it is neither the head comment of the next
    /// key nor a line after the end of an entry
    #[test]
    fn scalar_lines_which_look_like_comments() {
        let ignore = "paths:\n  a.yml:\n    ignore:\n      - |-\n        first line\n        # second line\n";
        let rules = "rules:\n  checkout-static-credentials:\n    level: warn\n    allow:\n";
        for (src, want) in [
            (
                format!("{ignore}require-shell: true\n"),
                format!("{ignore}rules:\n  require-shell: error\n"),
            ),
            (
                format!("{ignore}# shell\nrequire-shell: true\nrules:\n  unpinned-uses: warn\n"),
                format!("{ignore}rules:\n  # shell\n  unpinned-uses: warn\n  require-shell: error\n"),
            ),
            (
                "paths:\n  a.yml:\n    ignore:\n      - \"first\n        # second\"\n# shell\nrequire-shell: true\n".to_string(),
                "paths:\n  a.yml:\n    ignore:\n      - \"first\n        # second\"\n# shell\nrules:\n  require-shell: error\n"
                    .to_string(),
            ),
            (
                format!("{rules}      - |-\n        A\n        # B\nrequire-shell: true\n"),
                format!("{rules}      - |-\n        A\n        # B\n  require-shell: error\n"),
            ),
            (
                format!("{rules}      - 'A\n\n        # B'\n\nrequire-shell: true\n"),
                format!("{rules}      - 'A\n\n        # B'\n  require-shell: error\n\n"),
            ),
            // The blank lines which a block scalar keeps are in it too
            (
                format!("{rules}      - |+\n        A\n\nrequire-shell: true\n"),
                format!("{rules}      - |+\n        A\n\n  require-shell: error\n"),
            ),
            (
                format!("{rules}      - |\n        A\n\nrequire-shell: true\n"),
                format!("{rules}      - |\n        A\n  require-shell: error\n\n"),
            ),
        ] {
            let (out, migrated) = migrate_config(&src).unwrap();
            assert_eq!(migrated, ["require-shell"], "{src}");
            assert_eq!(out, want, "{src}");
            assert_eq!(multiline_scalars(&out), multiline_scalars(&src), "{src}");
        }
    }

    /// The guard which refuses a migration that would change what it does not migrate
    #[test]
    fn keeps_what_it_does_not_migrate() {
        let load = |s: &str| jactionlint_yaml::load(s).unwrap().root;
        let before = load("a: |-\n  x\n  # y\nrequire-shell: true\nprofile: strict\nrules: {u: warn}\n");
        let top = &before.content[0];
        let ok = "a: \"x\\n# y\"\nprofile: pedantic\nrules: {u: warn, require-shell: error}\n";
        assert_eq!(keeps_the_rest(top, &load(ok), true), Ok(()));
        let changed = |what: &str| {
            Err(format!("could not migrate the config: editing its text would change {what}; migrate it by hand"))
        };
        for (after, want) in [
            ("a: x\nprofile: pedantic\nrules: {u: warn, require-shell: error}\n", changed("the value of \"a\"")),
            ("a: \"x\\n# y\"\nb: 1\nprofile: pedantic\nrules: {u: warn}\n", changed("its top-level keys")),
            ("a: \"x\\n# y\"\nprofile: pedantic\nrules: {require-shell: error}\n", changed("the entries of \"rules\"")),
            ("a: \"x\\n# y\"\nprofile: pedantic\n", changed("the entries of \"rules\"")),
        ] {
            assert_eq!(keeps_the_rest(top, &load(after), true), want, "{after}");
        }
        // "profile" is kept when it is not migrated
        assert_eq!(keeps_the_rest(top, &load(ok), false), changed("the value of \"profile\""));
    }

    #[test]
    fn byte_order_mark() {
        // What v2 writes: yaml.v4 skips the mark and encodes the config without it
        for (src, want) in [
            ("\u{feff}require-shell: true\n", "rules:\n  require-shell: error\n"),
            ("\u{feff}# shell\nrequire-shell: true\n", "# shell\nrules:\n  require-shell: error\n"),
            (
                "\u{feff}rules:\n  unpinned-uses: warn\nrequire-shell: true\n",
                "rules:\n  unpinned-uses: warn\n  require-shell: error\n",
            ),
            ("\u{feff}profile: strict\n", "profile: pedantic\n"),
        ] {
            let (out, migrated) = migrate_config(src).unwrap();
            assert!(!migrated.is_empty(), "{src:?}");
            assert_eq!(out, want, "{src:?}");
        }
        let src = "\u{feff}rules: {}\n";
        assert_eq!(migrate_config(src).unwrap(), (src.to_string(), Vec::new()));
        // After a second mark, the lines of a block scalar are still known to be text, as in the tree
        let src = "\u{feff}\u{feff}\nconfig-variables:\n  - |\n    x\n\n    # y\nrequire-shell: true\n";
        let (out, migrated) = migrate_config(src).unwrap();
        assert_eq!(migrated, ["require-shell"]);
        assert_eq!(out, "\nconfig-variables:\n  - |\n    x\n\n    # y\nrules:\n  require-shell: error\n");
        // The columns of the first line are counted after both marks, which are dropped: v2 writes "profile: pedantic"
        // for the first. It also loses the first character of the lines after them, which the port does not
        let (out, migrated) = migrate_config("\u{feff}\u{feff}profile: strict\n").unwrap();
        assert_eq!((out.as_str(), migrated), ("profile: pedantic\n", vec!["profile".to_string()]));
        let (out, _) = migrate_config("\u{feff}\u{feff}profile: 'strict' # x\nrequire-shell: true\n").unwrap();
        assert_eq!(out, "profile: pedantic # x\nrules:\n  require-shell: error\n");
    }

    #[test]
    fn nothing_to_migrate() {
        for src in ["", "profile: pedantic\n", "# only a comment\n", "rules:\n  require-shell: error\n"] {
            let (out, migrated) = migrate_config(src).unwrap();
            assert!(migrated.is_empty());
            assert_eq!(out, src);
        }
    }

    #[test]
    fn errors() {
        for src in ["unknown-key: 1\n", "rules: [\n", "max-run-lines: -1\n", "rules:\n  nope: error\n"] {
            assert!(migrate_config(src).is_err(), "{src:?}");
        }
    }

    #[test]
    fn file() {
        let dir = std::env::temp_dir().join(format!("jal-migrate-{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        let p = dir.join("jactionlint.yaml");
        let p = p.to_str().unwrap();
        std::fs::write(p, "require-shell: true\n").unwrap();
        assert_eq!(migrate_config_file(p).unwrap(), ["require-shell"]);
        assert_eq!(std::fs::read_to_string(p).unwrap(), "rules:\n  require-shell: error\n");
        assert!(migrate_config_file(p).unwrap().is_empty());
        // UTF-16 with a byte order mark, which the config loader reads too; the file is written in UTF-8, as v2 does
        for bom in [[0xff, 0xfe], [0xfe, 0xff]] {
            let mut b = bom.to_vec();
            for u in "require-shell: true\n".encode_utf16() {
                let [lo, hi] = u.to_le_bytes();
                b.extend(if bom[0] == 0xff { [lo, hi] } else { [hi, lo] });
            }
            std::fs::write(p, &b).unwrap();
            assert!(crate::config::read_config_file(p).is_ok());
            assert_eq!(migrate_config_file(p).unwrap(), ["require-shell"]);
            assert_eq!(std::fs::read_to_string(p).unwrap(), "rules:\n  require-shell: error\n");
        }
        std::fs::write(p, b"\xef\xbb\xbfrequire-shell: true\n").unwrap();
        assert_eq!(migrate_config_file(p).unwrap(), ["require-shell"]);
        assert_eq!(std::fs::read_to_string(p).unwrap(), "rules:\n  require-shell: error\n");
        std::fs::write(p, b"\xff\xfer\x00:\x00").unwrap();
        assert!(migrate_config_file(p).is_err());
        // Bytes which do not decode in the first document are the error of v2, and the file is left as it is
        let bad = b"require-shell: true\nprofile: strict\n\xff\n";
        std::fs::write(p, bad).unwrap();
        assert_eq!(
            migrate_config_file(p).unwrap_err(),
            format!(
                "could not migrate config file {}: go-yaml load error in reader at <unknown position>: invalid leading \
                 UTF-8 octet (value: 255)",
                go_quote(p)
            )
        );
        assert_eq!(std::fs::read(p).unwrap(), bad);
        // Bytes which do not decode after the first document, which the parser does not read: the port keeps that
        // text as it is, so it refuses to write it rather than replace the bytes
        let mut bad = b"require-shell: true\n---\n".to_vec();
        bad.extend(b"a: 1\n".repeat(200));
        bad.extend(b"\xff\n");
        std::fs::write(p, &bad).unwrap();
        assert!(crate::config::read_config_file(p).is_ok());
        let e = migrate_config_file(p).unwrap_err();
        assert!(e.contains("the text after its first YAML document cannot be kept as it is"), "{e}");
        assert!(
            e.ends_with("go-yaml load error in reader at <unknown position>: invalid leading UTF-8 octet (value: 255)"),
            "{e}"
        );
        assert_eq!(std::fs::read(p).unwrap(), bad);
        std::fs::remove_dir_all(&dir).unwrap();
        assert_eq!(
            migrate_config_message("m.yml", &["a".to_string(), "b".to_string()]),
            "Config file \"m.yml\" was migrated. Replaced the deprecated keys with \"rules\": a, b\n"
        );
    }
}
