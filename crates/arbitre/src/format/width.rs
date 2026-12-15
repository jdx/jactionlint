//! The display width of text in a terminal, as go-runewidth measures it, so that the ^~~~ indicator lines up with
//! the same characters as in v2. The widths come from go-runewidth itself (`runewidth_table.rs`).

use std::sync::OnceLock;

use unicode_segmentation::UnicodeSegmentation;

use super::runewidth_table::{WIDTHS, WIDTHS_EAST_ASIAN};

/// Whether the widths are the ones of an East Asian locale: `RUNEWIDTH_EASTASIAN`, else the locale (`handleEnv`).
fn east_asian() -> bool {
    static EAST_ASIAN: OnceLock<bool> = OnceLock::new();
    *EAST_ASIAN.get_or_init(|| match std::env::var("RUNEWIDTH_EASTASIAN") {
        Ok(v) if !v.is_empty() => v == "1",
        _ => !cfg!(windows) && is_east_asian_locale(&locale()),
    })
}

fn locale() -> String {
    for k in ["LC_ALL", "LC_CTYPE", "LANG"] {
        if let Ok(v) = std::env::var(k)
            && !v.is_empty()
        {
            return v;
        }
    }
    String::new()
}

/// `IsEastAsian` of runewidth_posix.go, for the value of the locale.
fn is_east_asian_locale(locale: &str) -> bool {
    if locale == "POSIX" || locale == "C" {
        return false;
    }
    let b = locale.as_bytes();
    if b.len() > 1 && b[0] == b'C' && (b[1] == b'.' || b[1] == b'-') {
        return false;
    }
    // The charset after `ll_CC.` (`^[a-z][a-z][a-z]?(?:_[A-Z][A-Z])?\.(.+)`), else the whole value
    let mut charset = locale.to_lowercase();
    if let Some(rest) = locale_charset(locale) {
        charset = rest.to_lowercase();
    }
    if charset.ends_with("@cjk_narrow") {
        return false;
    }
    if let Some(i) = charset.find('@') {
        charset.truncate(i);
    }
    let max = match charset.as_str() {
        "utf-8" | "utf8" => 6,
        "jis" => 8,
        "eucjp" => 3,
        "euckr" | "euccn" | "sjis" | "cp932" | "cp51932" | "cp936" | "cp949" | "cp950" | "big5" | "gbk" | "gb2312" => 2,
        _ => 1,
    };
    max > 1
        && (!charset.starts_with('u')
            || locale.starts_with("ja")
            || locale.starts_with("ko")
            || locale.starts_with("zh"))
}

fn locale_charset(locale: &str) -> Option<&str> {
    let b = locale.as_bytes();
    let lower = |i: usize| b.get(i).is_some_and(u8::is_ascii_lowercase);
    let upper = |i: usize| b.get(i).is_some_and(u8::is_ascii_uppercase);
    if !lower(0) || !lower(1) {
        return None;
    }
    let mut ends = vec![2];
    if lower(2) {
        ends.push(3);
    }
    // The regular expression backtracks: try each way to read the language and the country
    for &end in ends.iter().rev() {
        let mut opts = vec![end];
        if b.get(end) == Some(&b'_') && upper(end + 1) && upper(end + 2) {
            opts.insert(0, end + 3);
        }
        for i in opts {
            if b.get(i) == Some(&b'.') && i + 1 < b.len() {
                return Some(&locale[i + 1..]);
            }
        }
    }
    None
}

/// `runewidth.RuneWidth`: the number of cells of the character, 0, 1 or 2.
pub fn rune_width(c: char) -> usize {
    let table = if east_asian() { WIDTHS_EAST_ASIAN } else { WIDTHS };
    let c = c as u32;
    let i = table.partition_point(|&(_, end, _)| end < c);
    match table.get(i) {
        Some(&(start, _, w)) if start <= c => w as usize,
        _ => 1,
    }
}

/// `runewidth.StringWidth`: the sum of the widths of the grapheme clusters, each the width of its first character
/// which has one.
pub fn string_width(s: &str) -> usize {
    s.graphemes(true).map(|g| g.chars().map(rune_width).find(|&w| w > 0).unwrap_or(0)).sum()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn widths() {
        assert_eq!(rune_width('a'), 1);
        assert_eq!(rune_width('\t'), 0);
        assert_eq!(rune_width('\u{301}'), 0);
        assert_eq!(rune_width('こ'), 2);
        assert_eq!(rune_width('😀'), 2);
        assert_eq!(string_width("aこ😀"), 5);
        // A family emoji is one cluster
        assert_eq!(string_width("👨\u{200d}👩\u{200d}👧"), 2);
    }

    #[test]
    fn east_asian_locales() {
        for (l, want) in [
            ("ja_JP.UTF-8", true),
            ("en_US.UTF-8", false),
            ("C", false),
            ("C.UTF-8", false),
            ("zh_CN.gb2312", true),
            ("ja_JP.UTF-8@cjk_narrow", false),
            ("ko", false),
            ("en_US.sjis", true),
        ] {
            assert_eq!(is_east_asian_locale(l), want, "{l}");
        }
    }
}
