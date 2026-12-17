//! The context hash of a finding, which the SARIF log puts in `partialFingerprints` (`sarifFingerprints` in
//! format.go). It is the context of the baseline (`computeBaselineInfo` in baseline.go): the rule, the enclosing job
//! or top-level key, and the normalized text of the line, without the message.
//!
//! The rest of the baseline is ported with the configuration (step 5 of docs/rust-port.md), which can take these
//! functions over.

use std::sync::LazyLock;

use jactionlint_core::Error;
use regex::bytes::Regex;
use sha2::{Digest, Sha256};

use super::source::decode_rune;
use crate::diagnostic::source_lines;

/// `unicode.IsSpace`.
fn is_go_space(c: char) -> bool {
    matches!(c, '\t' | '\n' | '\u{b}' | '\u{c}' | '\r' | ' ' | '\u{85}' | '\u{a0}')
        || (c as u32 > 0xff && c.is_whitespace())
}

/// `strings.Fields` joined with single spaces, on bytes which may not be UTF-8.
fn normalize_spaces(b: &[u8]) -> Vec<u8> {
    let mut out = Vec::new();
    let mut field = false;
    let mut i = 0;
    while i < b.len() {
        let (c, w) = decode_rune(&b[i..]);
        if is_go_space(c) {
            field = false;
        } else {
            if !field && !out.is_empty() {
                out.push(b' ');
            }
            field = true;
            out.extend_from_slice(&b[i..i + w]);
        }
        i += w;
    }
    out
}

/// `strings.TrimSpace`.
fn trim_space(b: &[u8]) -> &[u8] {
    let mut s = 0;
    while s < b.len() {
        let (c, w) = decode_rune(&b[s..]);
        if !is_go_space(c) {
            break;
        }
        s += w;
    }
    let mut e = b.len();
    while e > s {
        // Find the start of the last character
        let mut j = e - 1;
        while j > s && (b[j] & 0xc0) == 0x80 && e - j < 4 {
            j -= 1;
        }
        let (c, w) = decode_rune(&b[j..e]);
        if j + w != e {
            // Not one whole character: the last byte is invalid on its own
            break;
        }
        if !is_go_space(c) {
            break;
        }
        e = j;
    }
    &b[s..e]
}

fn line_indent(l: &[u8]) -> usize {
    l.iter().take_while(|&&b| b == b' ').count()
}

/// `yamlKeyOfLine`: the key of a `key:` line of a block mapping.
fn yaml_key_of_line(trimmed: &[u8]) -> Option<Vec<u8>> {
    static KEY_LINE: LazyLock<Regex> = LazyLock::new(|| {
        Regex::new(r#"^(?:"(?-u:[^"])*"|'(?-u:[^'])*'|[A-Za-z0-9_.\-/ ]+?)[\t\n\x0C\r ]*:(?:[\t\n\x0C\r ]|$)"#).unwrap()
    });
    if trimmed.is_empty() || trimmed.starts_with(b"#") || trimmed.starts_with(b"- ") || trimmed == b"-" {
        return None;
    }
    let m = KEY_LINE.find(trimmed)?.as_bytes();
    let m = trim_space(m);
    let m = trim_space(m.strip_suffix(b":").unwrap_or(m));
    let s = m.iter().position(|b| !matches!(b, b'"' | b'\'')).unwrap_or(m.len());
    let e = m.iter().rposition(|b| !matches!(b, b'"' | b'\'')).map_or(s, |i| i + 1);
    Some(m[s..e.max(s)].to_vec())
}

/// `baselineScopes`: for each line, the top-level key and the key just below it which contain the line, such as
/// `jobs/build`. It is empty when the structure is not found (flow style, documents without keys).
fn baseline_scopes(lines: &[&[u8]]) -> Vec<Vec<u8>> {
    let mut scopes = vec![Vec::new(); lines.len()];
    let (mut top_key, mut child) = (Vec::new(), Vec::new());
    let (mut in_top, mut broken) = (false, false);
    let mut child_indent: Option<usize> = None;
    for (i, l) in lines.iter().enumerate() {
        let t = trim_space(l);
        if t == b"---" || t == b"..." {
            in_top = false;
            continue; // the scope of the separator is empty
        }
        if line_indent(l) == 0
            && let Some(k) = yaml_key_of_line(l)
        {
            (top_key, child, in_top, broken, child_indent) = (k, Vec::new(), true, false, None);
            scopes[i] = top_key.clone();
            continue;
        }
        if !in_top {
            continue;
        }
        // The line after a top-level key belongs to the key just below it, found at the first indentation
        if !t.is_empty() && !t.starts_with(b"#") && !broken {
            let ind = line_indent(l);
            if ind == 0 {
                broken = true; // a line at the margin that is not a key ends the search
            } else {
                let ci = *child_indent.get_or_insert(ind);
                if ind == ci
                    && let Some(k) = yaml_key_of_line(t)
                {
                    child = k;
                }
            }
        }
        scopes[i] = top_key.clone();
        if !child.is_empty() {
            scopes[i].push(b'/');
            scopes[i].extend_from_slice(&child);
        }
    }
    scopes
}

/// `hashParts`: the first 16 hex digits of the SHA-256 of the parts, each followed by a NUL byte.
fn hash_parts(parts: &[&[u8]]) -> String {
    let mut h = Sha256::new();
    for p in parts {
        h.update(p);
        h.update([0]);
    }
    let digest = h.finalize();
    digest.iter().take(8).map(|b| format!("{b:02x}")).collect()
}

/// The context hash of each finding of a file (`context` of `computeBaselineInfo`).
/// The hash depends on the rule and the line only, so it is computed once for the findings of a rule on a line: a
/// line with 20,000 findings was normalized and hashed again for each of them.
pub fn context_hashes(errs: &[Error], src: &[u8]) -> Vec<String> {
    let lines = source_lines(src);
    let scopes = baseline_scopes(&lines);
    let mut done = std::collections::HashMap::<(usize, &str), String>::new();
    errs.iter()
        .map(|e| {
            done.entry((e.line, e.id.as_str()))
                .or_insert_with(|| {
                    let text = if e.line >= 1 && e.line <= lines.len() {
                        normalize_spaces(lines[e.line - 1])
                    } else {
                        Vec::new()
                    };
                    let scope: &[u8] = if e.line >= 1 && e.line <= scopes.len() { &scopes[e.line - 1] } else { b"" };
                    hash_parts(&[e.id.as_bytes(), scope, &text])
                })
                .clone()
        })
        .collect()
}

/// `sarifFingerprints`: the context hash of each finding and its number among the findings of the file with the same
/// hash, as `hash:n`.
pub fn sarif_fingerprints(errs: &[Error], src: &[u8]) -> Vec<String> {
    let mut seen = std::collections::HashMap::<String, usize>::new();
    context_hashes(errs, src)
        .into_iter()
        .map(|ctx| {
            let n = seen.entry(ctx.clone()).or_default();
            *n += 1;
            format!("{ctx}:{n}")
        })
        .collect()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn scopes() {
        let src =
            "on: push\njobs:\n  build:\n    runs-on: x\n    steps:\n      - run: a\n  \"test\":\n    runs-on: y\n";
        let lines = source_lines(src.as_bytes());
        let s: Vec<String> = baseline_scopes(&lines).into_iter().map(|v| String::from_utf8(v).unwrap()).collect();
        assert_eq!(
            s,
            [
                "on",
                "jobs",
                "jobs/build",
                "jobs/build",
                "jobs/build",
                "jobs/build",
                "jobs/test",
                "jobs/test",
                "jobs/test"
            ]
        );
    }

    #[test]
    fn helpers() {
        assert_eq!(normalize_spaces(b"  a \t b  "), b"a b");
        assert_eq!(trim_space(" \u{3000}a b\u{a0} ".as_bytes()), b"a b");
        assert_eq!(yaml_key_of_line(b"'x y' : 1"), Some(b"x y".to_vec()));
        assert_eq!(yaml_key_of_line(b"- a: b"), None);
        assert_eq!(yaml_key_of_line(b"a:b"), None);
        assert_eq!(hash_parts(&[]), "e3b0c44298fc1c14");
    }
}
