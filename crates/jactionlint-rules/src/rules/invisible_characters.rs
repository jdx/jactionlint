//! The port of rule_invisible_characters.go: invisible and bidirectional control characters anywhere in a file.
//!
//! The rule reads the bytes of the file, not the syntax tree: an invisible character is a problem wherever it is,
//! also in a file which does not parse, in a comment or in a key. It is a source rule (`sourceRule`, see
//! `SOURCE_RULES` of `rule.rs`) which the linter runs on every file it checks, workflows, actions and Dependabot
//! configurations alike.
//!
//! The classes of characters come from the Unicode tables of Go, which `TestRustInvisibleTable` writes to
//! `table.rs`, so that both implementations see the same version of Unicode.

// Written by the Go test in the layout it chooses, which rustfmt would change
#[rustfmt::skip]
mod table;

use jactionlint_config::Config;
use jactionlint_core::gofmt::go_quote;
use jactionlint_core::{Error, Fix, TextEdit};
use jactionlint_workflow::ast::go_space;
use jactionlint_workflow::comments::CommentIndex;

use crate::rule::SourceRule;

/// The ID and the kind of the findings.
const NAME: &str = "invisible-characters";

/// The source rule, which `rule::SOURCE_RULES` lists (`registerSourceRule`).
pub static SOURCE_RULE: SourceRule = SourceRule { name: NAME, ids: &[NAME], check: check_invisible_characters };

const RUNE_ERROR: char = '\u{FFFD}';

fn in_table(t: &[(u32, u32)], r: char) -> bool {
    let r = r as u32;
    t.binary_search_by(|&(lo, hi)| {
        if hi < r {
            std::cmp::Ordering::Less
        } else if lo > r {
            std::cmp::Ordering::Greater
        } else {
            std::cmp::Ordering::Equal
        }
    })
    .is_ok()
}

/// `invisibleNames`: the names of the invisible characters which are known by name.
fn invisible_known_name(r: char) -> Option<&'static str> {
    Some(match r as u32 {
        0x00AD => "SOFT HYPHEN",
        0x034F => "COMBINING GRAPHEME JOINER",
        0x061C => "ARABIC LETTER MARK",
        0x115F => "HANGUL CHOSEONG FILLER",
        0x1160 => "HANGUL JUNGSEONG FILLER",
        0x17B4 => "KHMER VOWEL INHERENT AQ",
        0x17B5 => "KHMER VOWEL INHERENT AA",
        0x180B => "MONGOLIAN FREE VARIATION SELECTOR ONE",
        0x180C => "MONGOLIAN FREE VARIATION SELECTOR TWO",
        0x180D => "MONGOLIAN FREE VARIATION SELECTOR THREE",
        0x180E => "MONGOLIAN VOWEL SEPARATOR",
        0x180F => "MONGOLIAN FREE VARIATION SELECTOR FOUR",
        0x200B => "ZERO WIDTH SPACE",
        0x200C => "ZERO WIDTH NON-JOINER",
        0x200D => "ZERO WIDTH JOINER",
        0x200E => "LEFT-TO-RIGHT MARK",
        0x200F => "RIGHT-TO-LEFT MARK",
        0x2028 => "LINE SEPARATOR",
        0x2029 => "PARAGRAPH SEPARATOR",
        0x202A => "LEFT-TO-RIGHT EMBEDDING",
        0x202B => "RIGHT-TO-LEFT EMBEDDING",
        0x202C => "POP DIRECTIONAL FORMATTING",
        0x202D => "LEFT-TO-RIGHT OVERRIDE",
        0x202E => "RIGHT-TO-LEFT OVERRIDE",
        0x2060 => "WORD JOINER",
        0x2061 => "FUNCTION APPLICATION",
        0x2062 => "INVISIBLE TIMES",
        0x2063 => "INVISIBLE SEPARATOR",
        0x2064 => "INVISIBLE PLUS",
        0x2066 => "LEFT-TO-RIGHT ISOLATE",
        0x2067 => "RIGHT-TO-LEFT ISOLATE",
        0x2068 => "FIRST STRONG ISOLATE",
        0x2069 => "POP DIRECTIONAL ISOLATE",
        0x206A => "INHIBIT SYMMETRIC SWAPPING",
        0x206B => "ACTIVATE SYMMETRIC SWAPPING",
        0x206C => "INHIBIT ARABIC FORM SHAPING",
        0x206D => "ACTIVATE ARABIC FORM SHAPING",
        0x206E => "NATIONAL DIGIT SHAPES",
        0x206F => "NOMINAL DIGIT SHAPES",
        0x3164 => "HANGUL FILLER",
        0xFEFF => "ZERO WIDTH NO-BREAK SPACE (BYTE ORDER MARK)",
        0xFFA0 => "HALFWIDTH HANGUL FILLER",
        0xFFF9 => "INTERLINEAR ANNOTATION ANCHOR",
        0xFFFA => "INTERLINEAR ANNOTATION SEPARATOR",
        0xFFFB => "INTERLINEAR ANNOTATION TERMINATOR",
        0xE0001 => "LANGUAGE TAG",
        0x0085 => "NEXT LINE",
        _ => return None,
    })
}

/// `isBidiControl`: the character changes the direction in which the text around it is displayed.
fn is_bidi_control(r: char) -> bool {
    let r = r as u32;
    r == 0x061C || r == 0x200E || r == 0x200F || (0x202A..=0x202E).contains(&r) || (0x2066..=0x2069).contains(&r)
}

/// `invisibleName`: describes a character for a message, such as "U+202E RIGHT-TO-LEFT OVERRIDE".
fn invisible_name(r: char) -> String {
    let c = r as u32;
    let name = match invisible_known_name(r) {
        Some(n) => n.to_string(),
        None if c < 0x20 || c == 0x7F => "CONTROL CHARACTER".to_string(),
        None if (0x80..0xA0).contains(&c) => "CONTROL CHARACTER".to_string(),
        None if (0xFE00..=0xFE0F).contains(&c) => format!("VARIATION SELECTOR-{}", c - 0xFE00 + 1),
        None if (0xE0100..=0xE01EF).contains(&c) => format!("VARIATION SELECTOR-{}", c - 0xE0100 + 17),
        None if (0xE0020..=0xE007E).contains(&c) => {
            format!("TAG CHARACTER {}", char::from_u32(c - 0xE0000).unwrap_or(RUNE_ERROR))
        }
        None if c == 0xE007F => "CANCEL TAG".to_string(),
        None if in_table(table::FORMAT, r) => "FORMAT CHARACTER".to_string(),
        None if in_table(table::PRIVATE_USE, r) => "PRIVATE USE CHARACTER".to_string(),
        None => "INVISIBLE CHARACTER".to_string(),
    };
    format!("U+{c:04X} {name}")
}

/// `isInvisible`: the character is displayed as nothing, or changes how other text is displayed.
pub fn is_invisible(r: char) -> bool {
    in_table(table::INVISIBLE, r)
}

/// `isEmojiModifier`: a skin tone modifier or a variation selector which can follow an emoji.
fn is_emoji_modifier(r: char) -> bool {
    let r = r as u32;
    (0x1F3FB..=0x1F3FF).contains(&r) || r == 0xFE0F || r == 0xFE0E
}

/// `isEmojiBase`: the character can be an element of an emoji sequence.
fn is_emoji_base(r: char) -> bool {
    let r = r as u32;
    if matches!(r, 0x00A9 | 0x00AE | 0x203C | 0x2049 | 0x2122 | 0x2139 | 0x3030 | 0x303D | 0x3297 | 0x3299) {
        return true;
    }
    // Arrows, technical, shapes, miscellaneous and dingbat symbols, supplemental arrows and symbols
    if (0x2190..=0x2BFF).contains(&r) {
        return true;
    }
    // Pictographs, emoticons, transport, supplemental and extended symbols
    (0x1F000..=0x1FAFF).contains(&r)
}

/// `utf8.DecodeRune`: an invalid byte is U+FFFD of size 1, and the end of the input U+FFFD of size 0.
fn decode_rune(b: &[u8]) -> (char, usize) {
    if b.is_empty() {
        return (RUNE_ERROR, 0);
    }
    for w in 1..=b.len().min(4) {
        if let Ok(s) = std::str::from_utf8(&b[..w])
            && let Some(c) = s.chars().next()
        {
            return (c, w);
        }
    }
    (RUNE_ERROR, 1)
}

/// `utf8.DecodeLastRune`.
fn decode_last_rune(p: &[u8]) -> (char, usize) {
    let end = p.len();
    if end == 0 {
        return (RUNE_ERROR, 0);
    }
    let mut start = end - 1;
    if p[start] < 0x80 {
        return (p[start] as char, 1);
    }
    let lim = end.saturating_sub(4);
    while start > lim {
        start -= 1;
        if p[start] & 0xC0 != 0x80 {
            break;
        }
    }
    let (r, size) = decode_rune(&p[start..end]);
    if start + size != end {
        return (RUNE_ERROR, 1);
    }
    (r, size)
}

fn rune_before(src: &[u8], i: usize) -> (char, usize) {
    if i == 0 {
        return (RUNE_ERROR, 0);
    }
    decode_last_rune(&src[..i])
}

fn rune_after(src: &[u8], i: usize) -> (char, usize) {
    if i >= src.len() {
        return (RUNE_ERROR, 0);
    }
    decode_rune(&src[i..])
}

/// `emojiBefore`: the character before the offset which is the base of an emoji sequence, skipping modifiers.
fn emoji_before(src: &[u8], mut i: usize) -> Option<(char, bool)> {
    loop {
        let (r, n) = rune_before(src, i);
        if n == 0 {
            return None;
        }
        if is_emoji_modifier(r) {
            i -= n;
            continue;
        }
        return Some((r, is_emoji_base(r) || r == '\u{20E3}'));
    }
}

fn is_rtl_letter(r: char) -> bool {
    in_table(table::RTL_LETTER, r)
}

fn in_joiner_script(r: char) -> bool {
    in_table(table::JOINER_SCRIPT, r)
}

/// `legitimate`: whether the invisible character `r` at `src[i..i + n]` is a part of correct text rather than a
/// hidden character: the byte order mark at the start of a file, the joiners and variation selectors of emoji, the
/// joiners of the scripts which need them, the variation selectors of CJK and Mongolian text, the tags of flags, and
/// the direction marks next to right-to-left letters.
pub fn legitimate(src: &[u8], i: usize, n: usize, r: char) -> bool {
    Neighbors::default().legitimate(src, i, n, r)
}

/// What [`Neighbors::legitimate`] learned about the characters around a sequence of joiners, direction marks or
/// tags. The answers are the same for every character of such a sequence, so a caller which asks about the
/// characters of a source in order reads each sequence once rather than once per character of it. Any order of
/// questions gets the same answers.
#[derive(Default)]
struct Neighbors {
    /// The end of the last joiner, and the character before the joiners which precede it, with its size (`None`
    /// when only joiners precede it).
    joiner: Option<(usize, Option<(char, usize)>)>,
    /// The start and the end of a sequence of direction marks, and whether a right-to-left letter is next to it.
    marks: Option<(usize, usize, bool)>,
    /// The end of the last tag other than the cancel tag, and whether the tags before it follow a waving black flag.
    tag_flag: Option<(usize, bool)>,
    /// The start and the end of a sequence of tags, and its last character.
    tags: Option<(usize, usize, u32)>,
}

fn is_direction_mark(r: char) -> bool {
    matches!(r as u32, 0x061C | 0x200E | 0x200F)
}

impl Neighbors {
    fn legitimate(&mut self, src: &[u8], i: usize, n: usize, r: char) -> bool {
        let (prev, pn) = rune_before(src, i);
        let (next, nn) = rune_after(src, i + n);
        let c = r as u32;
        match c {
            0xFEFF => i == 0,
            0x200D | 0x200C => {
                if c == 0x200D
                    && let Some((b, true)) = emoji_before(src, i)
                    && b != '\u{20E3}'
                    && nn > 0
                    && is_emoji_base(next)
                {
                    return true;
                }
                // The joiners must have a letter on both sides, which are of a script that needs them. Other joiners
                // are skipped when looking for the letter before.
                let before = match self.joiner {
                    Some((end, before)) if end == i && matches!(prev, '\u{200C}' | '\u{200D}') => before,
                    _ => {
                        let mut j = i;
                        let mut before = None;
                        while j > 0 {
                            let (p, k) = rune_before(src, j);
                            if p != '\u{200C}' && p != '\u{200D}' {
                                before = Some((p, k));
                                break;
                            }
                            j -= k;
                        }
                        before
                    }
                };
                self.joiner = Some((i + n, before));
                let (prev, pn) = before.unwrap_or((prev, pn));
                pn > 0 && nn > 0 && in_joiner_script(prev) && in_joiner_script(next)
            }
            0xFE0F | 0xFE0E => {
                if pn == 0 {
                    false
                } else if is_emoji_base(prev) || ('\u{2190}'..='\u{21FF}').contains(&prev) || in_table(table::HAN, prev)
                {
                    true
                } else if prev.is_ascii_digit() || prev == '#' || prev == '*' {
                    c == 0xFE0F && next == '\u{20E3}' // keycap sequence
                } else {
                    false
                }
            }
            // Variation sequences of CJK ideographs, and of mathematical symbols
            0xFE00..=0xFE0D | 0xE0100..=0xE01EF => {
                pn > 0 && (in_table(table::HAN, prev) || (c == 0xFE00 && in_table(table::MATH_SYMBOL, prev)))
            }
            0x180B..=0x180F => {
                pn > 0
                    && in_table(table::MONGOLIAN, prev)
                    && (c != 0x180E || (nn > 0 && in_table(table::MONGOLIAN, next)))
            }
            0xE0020..=0xE007F => {
                // The tags of a subdivision flag follow the waving black flag and end with a cancel tag
                let flag = match self.tag_flag {
                    Some((end, flag)) if end == i && (0xE0020..=0xE007E).contains(&(prev as u32)) => flag,
                    _ => {
                        let mut start = i;
                        loop {
                            let (p, k) = rune_before(src, start);
                            if k == 0 || !(0xE0020..=0xE007E).contains(&(p as u32)) {
                                break p == '\u{1F3F4}';
                            }
                            start -= k;
                        }
                    }
                };
                if c != 0xE007F {
                    self.tag_flag = Some((i + n, flag));
                }
                if !flag {
                    return false;
                }
                let last = match self.tags {
                    Some((start, end, last)) if start <= i && i < end => last,
                    _ => {
                        let mut end = i;
                        let mut last = 0u32;
                        loop {
                            let (q, k) = rune_after(src, end);
                            if k == 0 || !(0xE0020..=0xE007F).contains(&(q as u32)) {
                                break;
                            }
                            last = q as u32;
                            end += k;
                        }
                        self.tags = Some((i, end, last));
                        last
                    }
                };
                last == 0xE007F || c == 0xE007F
            }
            0x061C | 0x200E | 0x200F => {
                // Direction marks belong to right-to-left text: they have a letter of it next to them
                if let Some((start, end, rtl)) = self.marks
                    && start <= i
                    && i < end
                {
                    return rtl;
                }
                let mut start = i;
                let before = loop {
                    let (q, k) = rune_before(src, start);
                    if k == 0 || !is_direction_mark(q) {
                        break k > 0 && is_rtl_letter(q);
                    }
                    start -= k;
                };
                let mut end = i + n;
                let after = loop {
                    let (q, k) = rune_after(src, end);
                    if k == 0 || !is_direction_mark(q) {
                        break k > 0 && is_rtl_letter(q);
                    }
                    end += k;
                };
                self.marks = Some((start, end, before || after));
                before || after
            }
            _ => false,
        }
    }
}

/// `invisibleRun`: a sequence of adjacent invisible characters, by byte offsets.
struct InvisibleRun {
    start: usize,
    end: usize,
    chars: Vec<char>,
}

/// `findInvisibleRuns`: the invisible characters of the source which are not legitimate, adjacent ones grouped.
fn find_invisible_runs(src: &[u8]) -> Vec<InvisibleRun> {
    let mut runs: Vec<InvisibleRun> = Vec::new();
    let mut neighbors = Neighbors::default();
    // Fast path: ASCII without controls, which is nearly every file
    if src.iter().all(|&b| !(b >= 0x80 || (b < 0x20 && b != b'\t' && b != b'\n' && b != b'\r') || b == 0x7F)) {
        return runs;
    }
    let mut i = 0;
    while i < src.len() {
        let (r, n) = decode_rune(&src[i..]);
        if r == RUNE_ERROR && n <= 1 {
            i += 1;
            continue;
        }
        if !is_invisible(r) || neighbors.legitimate(src, i, n, r) {
            i += n;
            continue;
        }
        match runs.last_mut() {
            Some(last) if last.end == i => {
                last.end = i + n;
                last.chars.push(r);
            }
            _ => runs.push(InvisibleRun { start: i, end: i + n, chars: vec![r] }),
        }
        i += n;
    }
    runs
}

/// `invisibleLineContext`: what a line of a YAML file belongs to.
///
/// The keys are slices of the source: a block scalar's key is shared by every line of its content, so a copy per line
/// took 10 GB for a 1 MB key over 10,000 lines.
#[derive(Default, Clone, Copy)]
struct LineContext<'a> {
    /// The key of the block scalar the line is the content of.
    block: &'a [u8],
    in_block: bool,
    /// The key of the mapping entry the line starts.
    key: &'a [u8],
    /// The byte offset of the ":" of the key in the line.
    key_end: Option<usize>,
}

fn find(s: &[u8], pat: &[u8]) -> Option<usize> {
    if pat.len() > s.len() {
        return None;
    }
    s.windows(pat.len()).position(|w| w == pat)
}

fn trim_left_spaces(s: &[u8]) -> &[u8] {
    let n = s.iter().take_while(|&&b| b == b' ').count();
    &s[n..]
}

/// `strings.TrimSpace` on bytes: Unicode white space at both ends, as Go decodes it.
fn trim_space(mut s: &[u8]) -> &[u8] {
    loop {
        let (r, n) = decode_rune(s);
        if n == 0 || !go_space(r) || (r == RUNE_ERROR && n == 1) {
            break;
        }
        s = &s[n..];
    }
    loop {
        let (r, n) = decode_last_rune(s);
        if n == 0 || !go_space(r) || (r == RUNE_ERROR && n == 1) {
            break;
        }
        s = &s[..s.len() - n];
    }
    s
}

/// `classifyLines`: the context of every line, from a lightweight reading of the YAML structure: which lines are the
/// content of a block scalar, and the key which owns it.
fn classify_lines<'a>(lines: &[&'a [u8]]) -> Vec<LineContext<'a>> {
    let mut ctx = vec![LineContext::default(); lines.len()];
    let mut in_block = false;
    let mut block_key: &[u8] = &[];
    let mut block_indent = 0;
    for (i, &line) in lines.iter().enumerate() {
        let trimmed = trim_left_spaces(line);
        let indent = line.len() - trimmed.len();
        if in_block {
            if trim_space(line).is_empty() || indent > block_indent {
                ctx[i].in_block = true;
                ctx[i].block = block_key;
                continue;
            }
            in_block = false;
        }
        // "- key: value" and "key: value"
        let mut rest = trimmed;
        let mut off = indent;
        while rest.starts_with(b"- ") {
            rest = trim_left_spaces(&rest[2..]);
            off = line.len() - rest.len();
        }
        let Some(key) = yaml_key(rest) else { continue };
        let colon = find(rest, b":").expect("a key ends with ':'");
        let quoted = rest[0] == b'"' || rest[0] == b'\'';
        ctx[i].key_end = Some(off + colon);
        let mut val = &rest[colon + 1..];
        if quoted {
            // Quoted key: the colon follows the closing quote
            let c = find(&rest[key.len() + 2..], b":").expect("a quoted key is followed by ':'");
            ctx[i].key_end = Some(off + key.len() + 2 + c);
            val = &rest[key.len() + 2 + c + 1..];
        }
        if let Some(j) = find(val, b" #") {
            val = &val[..j];
        }
        let val = trim_space(val);
        if !val.is_empty()
            && (val[0] == b'|' || val[0] == b'>')
            && val[1..].iter().all(|&b| b == b'+' || b == b'-' || b.is_ascii_digit())
        {
            in_block = true;
            block_key = key;
            block_indent = off;
        }
        ctx[i].key = key;
    }
    ctx
}

/// `yamlKey`: the key, if the text starts a "key:" mapping entry.
fn yaml_key(s: &[u8]) -> Option<&[u8]> {
    if s.is_empty() {
        return None;
    }
    if s[0] == b'"' || s[0] == b'\'' {
        let end = s[1..].iter().position(|&b| b == s[0])?;
        let rest = &s[end + 2..];
        if rest.starts_with(b":") {
            return Some(&s[1..end + 1]);
        }
        return None;
    }
    let mut i = find(s, b":");
    while let Some(at) = i {
        if at + 1 == s.len() || s[at + 1] == b' ' || s[at + 1] == b'\t' {
            let k = trim_space(&s[..at]);
            if k.is_empty() || (k.iter().any(|b| b" \t{}[]".contains(b)) && !k.starts_with(b"${{")) {
                return None;
            }
            return Some(k);
        }
        let j = find(&s[at + 1..], b":")?;
        i = Some(at + 1 + j);
    }
    None
}

/// `describePlace`: the place of a column of a line, as a noun phrase for a message.
fn describe_place(c: &LineContext, byte_off: usize, in_comment: bool, in_expr: bool) -> String {
    if in_comment {
        return "a comment".to_string();
    }
    if in_expr {
        return "an expression".to_string();
    }
    let key = if c.in_block {
        c.block
    } else {
        if c.key_end.is_some_and(|k| byte_off <= k) {
            return format!("the key {}", quote_key(c.key));
        }
        c.key
    };
    match key {
        b"run" => "a run: script".to_string(),
        b"script" => "a script".to_string(),
        b"uses" => "a uses: reference".to_string(),
        b"if" => "a condition".to_string(),
        b"shell" => "a shell: value".to_string(),
        b"" => "a value".to_string(),
        k => format!("the value of {}", quote_key(k)),
    }
}

/// The most characters of a key that a message quotes.
const KEY_EXCERPT: usize = 40;

/// The key quoted for a message, or its first [`KEY_EXCERPT`] characters and "..." for a longer one: each finding in a key or
/// its value names the key, so 10,000 findings in a 30 KB key quoted it whole in about 1 GB of messages. The range of the
/// finding locates the character.
///
/// Only the bytes of the first `KEY_EXCERPT + 1` characters are decoded, so that each finding does not read the whole
/// key: a character, or an invalid sequence that becomes one U+FFFD, is at most 4 bytes, and decoding is the same for
/// the characters before a cut.
fn quote_key(k: &[u8]) -> String {
    let k = String::from_utf8_lossy(&k[..k.len().min((KEY_EXCERPT + 1) * 4)]);
    match k.char_indices().nth(KEY_EXCERPT) {
        Some((i, _)) => format!("{}...", go_quote(&k[..i])),
        None => go_quote(&k),
    }
}

/// The number of characters of the bytes as Go counts them (`utf8.RuneCount`): an invalid byte is one.
fn rune_count(mut b: &[u8]) -> usize {
    let mut n = 0;
    while !b.is_empty() {
        let (_, w) = decode_rune(b);
        b = &b[w..];
        n += 1;
    }
    n
}

/// `checkInvisibleCharacters`.
fn check_invisible_characters(src: &[u8], cfg: &Config) -> Vec<Error> {
    if !cfg.rule_enabled(NAME) {
        return Vec::new();
    }
    if let Some(enc) = non_utf8_encoding(src) {
        // Every character has NUL bytes next to it, so one finding for each of them would only bury the cause
        let mut e = Error::new(
            NAME,
            NAME,
            1,
            1,
            format!(
                "the file is encoded in {enc}, not in UTF-8, so every character of it has NUL bytes next to it. save it as UTF-8"
            ),
        );
        e.end_line = 1;
        e.end_column = 1;
        return vec![e];
    }
    let runs = find_invisible_runs(src);
    if runs.is_empty() {
        return Vec::new();
    }
    let raw_lines: Vec<&[u8]> = src.split(|&b| b == b'\n').collect();
    let lines: Vec<&[u8]> = raw_lines.iter().map(|l| l.strip_suffix(b"\r").unwrap_or(l)).collect();
    let ctx = classify_lines(&lines);
    let comments = CommentIndex::new(&String::from_utf8_lossy(src));

    // Byte offsets of the lines
    let mut line_start = Vec::with_capacity(raw_lines.len());
    let mut off = 0;
    for l in &raw_lines {
        line_start.push(off);
        off += l.len() + 1;
    }
    let mut errs = Vec::new();
    // The runs are in the order of the source, so the columns and the expressions are read in one pass
    let mut expr = ExpressionState::default();
    let (mut col_line, mut col_off, mut col_count) = (usize::MAX, 0, 0);
    for run in runs {
        let line = line_start.partition_point(|&s| s <= run.start) - 1;
        if line != col_line {
            (col_line, col_off, col_count) = (line, line_start[line], 0);
        }
        col_count += rune_count(&src[col_off..run.start]);
        col_off = run.start;
        let col = col_count + 1;
        let byte_off = run.start - line_start[line];
        let in_comment = comments.at(line + 1).is_some_and(|c| c.column < col);
        // A comment is described as one, inside an expression or not
        let in_expr = !in_comment && expr.inside(src, run.start);

        let place = describe_place(&ctx[line], byte_off, in_comment, in_expr);
        let names: Vec<String> = run.chars.iter().take(3).map(|&r| invisible_name(r)).collect();
        let bidi = run.chars.iter().any(|&r| is_bidi_control(r) && !matches!(r as u32, 0x061C | 0x200E | 0x200F));
        let what = if run.chars.len() > 3 {
            format!("{} invisible characters ({} and {} more)", run.chars.len(), names.join(", "), run.chars.len() - 3)
        } else if run.chars.len() > 1 {
            format!("{} invisible characters ({})", run.chars.len(), names.join(", "))
        } else {
            format!("invisible character {}", names.join(", "))
        };
        let why = if bidi {
            "it changes the order in which the text around it is displayed, so the code can run differently from how it reads"
        } else {
            "it is not shown by editors or by the diff view of GitHub, so it can hide what the text really is"
        };
        let mut msg = format!("{what} in {place}: {why}. remove it");
        if place.starts_with("the value of") || place == "a value" {
            msg.push_str(", or write it as an escape in a double quoted string such as \"\\u200b\" if it is needed");
        }
        let mut e = Error::new(NAME, NAME, line + 1, col, msg);
        e.end_line = line + 1;
        e.end_column = col + run.chars.len();
        e.fix = Some(Fix {
            description: "Remove the invisible characters".to_string(),
            unsafe_: false,
            edits: vec![TextEdit { start: run.start, end: run.end, new_text: String::new() }],
        });
        errs.push(e);
    }
    errs
}

/// `nonUTF8Encoding`: the Unicode encoding of a file which starts with the byte order mark of UTF-16 or UTF-32.
fn non_utf8_encoding(src: &[u8]) -> Option<&'static str> {
    if src.starts_with(&[0xFF, 0xFE, 0x00, 0x00]) {
        Some("UTF-32 (little endian)")
    } else if src.starts_with(&[0x00, 0x00, 0xFE, 0xFF]) {
        Some("UTF-32 (big endian)")
    } else if src.starts_with(&[0xFF, 0xFE]) {
        Some("UTF-16 (little endian)")
    } else if src.starts_with(&[0xFE, 0xFF]) {
        Some("UTF-16 (big endian)")
    } else {
        None
    }
}

/// `insideExpression`: the offset is inside `${{ ... }}`, after an opening which is not closed before it.
#[cfg(test)]
fn inside_expression(src: &[u8], off: usize) -> bool {
    let head = &src[..off];
    let Some(i) = head.windows(3).rposition(|w| w == b"${{") else { return false };
    find(&head[i..], b"}}").is_none()
}

/// `insideExpression` for offsets in increasing order, which reads the source once for all of them.
#[derive(Default)]
struct ExpressionState {
    /// The bytes before this offset are read.
    end: usize,
    /// The offset of the last `${{` read.
    open: Option<usize>,
    /// A `}}` follows the last `${{`.
    closed: bool,
}

impl ExpressionState {
    /// Whether the offset is inside `${{ ... }}`, after an opening which is not closed before it. The offset must not
    /// be before the one of the previous call.
    fn inside(&mut self, src: &[u8], off: usize) -> bool {
        debug_assert!(off >= self.end, "offsets out of order");
        while self.end < off {
            self.end += 1;
            let e = self.end;
            if e >= 3 && &src[e - 3..e] == b"${{" {
                (self.open, self.closed) = (Some(e - 3), false);
            } else if e >= 2 && &src[e - 2..e] == b"}}" && self.open.is_some() {
                self.closed = true;
            }
        }
        self.open.is_some() && !self.closed
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn check(src: &str) -> Vec<Error> {
        check_invisible_characters(src.as_bytes(), &Config::default())
    }

    fn wf_with_run(run: &str) -> String {
        format!("on: push\njobs:\n  a:\n    runs-on: ubuntu-latest\n    steps:\n      - run: {run}\n")
    }

    /// The source with the fixes of the findings applied.
    fn fixed(src: &str, errs: &[Error]) -> String {
        let mut edits: Vec<&TextEdit> = errs.iter().flat_map(|e| &e.fix.as_ref().unwrap().edits).collect();
        edits.sort_by_key(|e| std::cmp::Reverse(e.start));
        let mut b = src.as_bytes().to_vec();
        for e in edits {
            b.splice(e.start..e.end, e.new_text.bytes());
        }
        String::from_utf8(b).unwrap()
    }

    #[test]
    fn reported() {
        let cases: Vec<(&str, String, usize, usize, &str)> = vec![
            ("zero width space in a run", wf_with_run("echo a\u{200b}b"), 6, 20, "a run: script"),
            ("bidi override in a run", wf_with_run("echo \u{202e}evil"), 6, 19, "a run: script"),
            ("isolate in a block run", "on: push\njobs:\n  a:\n    runs-on: ubuntu-latest\n    steps:\n      - run: |\n          echo hi\n          echo \u{2066}x\n".into(), 8, 16, "a run: script"),
            ("word joiner in uses", "on: push\njobs:\n  a:\n    runs-on: ubuntu-latest\n    steps:\n      - uses: actions/checkout\u{2060}@v4\n".into(), 6, 31, "a uses: reference"),
            ("in an expression", "on: push\njobs:\n  a:\n    runs-on: ubuntu-latest\n    if: github.actor == 'a\u{200b}b'\n    steps:\n      - run: echo\n".into(), 5, 27, "a condition"),
            ("in an expression inside a run", wf_with_run("echo ${{ github.ref\u{200b} }}"), 6, 33, "an expression"),
            ("in a comment", "# v4\u{202e}\non: push\njobs:\n  a:\n    runs-on: ubuntu-latest\n    steps:\n      - run: echo\n".into(), 1, 5, "a comment"),
            ("in an inline comment", wf_with_run("echo hi # ok\u{200b}"), 6, 26, "a comment"),
            ("in a name", "name: a\u{200b}b\non: push\njobs:\n  a:\n    runs-on: ubuntu-latest\n    steps:\n      - run: echo\n".into(), 1, 8, "the value of \"name\""),
            ("in a key", "on: push\njobs:\n  a:\n    runs-on: ubuntu-latest\n    steps:\n      - na\u{200b}me: x\n        run: echo\n".into(), 6, 11, "the key"),
            ("byte order mark in the middle", wf_with_run("echo a\u{feff}b"), 6, 20, "a run: script"),
            ("variation selector after a latin letter", wf_with_run("echo a\u{fe01}"), 6, 20, "a run: script"),
            ("tag characters after a latin letter", wf_with_run("echo a\u{e0041}\u{e007f}"), 6, 20, "a run: script"),
            ("direction mark in latin text", wf_with_run("echo a\u{200f}b"), 6, 20, "a run: script"),
            ("joiner between latin letters", wf_with_run("echo a\u{200d}b"), 6, 20, "a run: script"),
            ("private use character", wf_with_run("echo hi \u{e000}\u{e001}"), 6, 22, "a run: script"),
            ("private use character of a supplementary plane", wf_with_run("echo hi \u{f0000}\u{10fffd}"), 6, 22, "a run: script"),
            ("escape character", wf_with_run("'echo \x1b[0m'"), 6, 20, "a run: script"),
            ("soft hyphen", wf_with_run("echo a\u{ad}b"), 6, 20, "a run: script"),
            ("hangul filler", wf_with_run("echo a\u{3164}b"), 6, 20, "a run: script"),
            ("line separator", "name: a\u{2028}b\non: push\njobs:\n  a:\n    runs-on: ubuntu-latest\n    steps:\n      - run: echo\n".into(), 1, 8, "the value of \"name\""),
        ];
        for (what, src, line, col, place) in cases {
            let errs = check(&src);
            assert_eq!(errs.len(), 1, "{what}: {errs:?}");
            let e = &errs[0];
            assert_eq!((e.line, e.column), (line, col), "{what}: {}", e.message);
            assert!(e.message.contains(place), "{what}: want {place:?} in {:?}", e.message);
            let fix = e.fix.as_ref().unwrap();
            assert!(!fix.unsafe_, "{what}");
            let f = fixed(&src, &errs);
            assert!(check(&f).is_empty(), "{what}: errors remain after the fix");
            assert!(f.chars().all(|r| !is_invisible(r) || r == '\t'), "{what}: {f:?}");
        }
    }

    #[test]
    fn private_use_name() {
        for run in ["echo hi \u{e000}\u{e001}", "echo hi \u{f0000}\u{10fffd}"] {
            let errs = check(&wf_with_run(run));
            assert!(
                errs.len() == 1 && errs[0].message.matches("PRIVATE USE CHARACTER").count() == 2,
                "{run:?}: {errs:?}"
            );
        }
    }

    #[test]
    fn allowed() {
        let mut cases: Vec<(&str, String)> = vec![
            ("ascii", wf_with_run("echo hi")),
            ("escaped private-use BMP", wf_with_run("echo hi \\ue000\\ue001")),
            ("escaped private-use planes", wf_with_run("echo hi \\U000f0000\\U0010fffd")),
            ("byte order mark at the start", format!("\u{feff}{}", wf_with_run("echo hi"))),
            (
                "japanese",
                format!(
                    "# \u{30c6}\u{30b9}\u{30c8}\u{3067}\u{3059}\n{}",
                    wf_with_run("echo \u{3053}\u{3093}\u{306b}\u{3061}\u{306f}")
                ),
            ),
            ("chinese", wf_with_run("echo \u{4f60}\u{597d}\u{ff0c}\u{4e16}\u{754c}")),
            ("russian", wf_with_run("echo \u{041f}\u{0440}\u{0438}\u{0432}\u{0435}\u{0442}")),
            ("accented", wf_with_run("echo caf\u{e9} e\u{301}")),
            ("hangul", wf_with_run("echo \u{d55c}\u{ae00}")),
            ("devanagari with a joiner", wf_with_run("echo \u{915}\u{94d}\u{200d}\u{937}")),
            ("persian with a zwnj", wf_with_run("echo \u{645}\u{6cc}\u{200c}\u{62e}\u{648}\u{627}\u{647}\u{645}")),
            ("hebrew with an rlm", wf_with_run("echo \u{5e9}\u{5dc}\u{5d5}\u{5dd}\u{200f}!")),
            ("arabic with an alm", wf_with_run("echo \u{645}\u{631}\u{62d}\u{628}\u{627}\u{61c}!")),
            ("arabic prefix format char", wf_with_run("echo \u{600}\u{661}\u{662}")),
            ("emoji", wf_with_run("echo \u{1f680}")),
            ("emoji with a variation", wf_with_run("echo \u{2764}\u{fe0f} \u{2714}\u{fe0f}")),
            ("emoji zwj family", wf_with_run("echo \u{1f468}\u{200d}\u{1f469}\u{200d}\u{1f467}")),
            ("emoji zwj with skin tone", wf_with_run("echo \u{1f9d1}\u{1f3fd}\u{200d}\u{1f4bb}")),
            ("emoji zwj with a variation", wf_with_run("echo \u{2764}\u{fe0f}\u{200d}\u{1f525}")),
            ("information source", wf_with_run("echo \u{2139}\u{fe0f} \u{2194}\u{fe0f} \u{a9}\u{fe0f}")),
            ("keycap", wf_with_run("echo 1\u{fe0f}\u{20e3}")),
            ("subdivision flag", wf_with_run("echo \u{1f3f4}\u{e0067}\u{e0062}\u{e0065}\u{e006e}\u{e0067}\u{e007f}")),
            ("cjk variation sequence", wf_with_run("echo \u{845b}\u{e0100}")),
            ("mongolian", wf_with_run("echo \u{1820}\u{180b}\u{1821}")),
            ("hash keycap", wf_with_run("echo #\u{fe0f}\u{20e3} *\u{fe0f}\u{20e3}")),
            ("heart with text selector", wf_with_run("echo \u{2764}\u{fe0e} \u{1f600}\u{fe0f}")),
            ("tab and crlf", wf_with_run("echo\thi").replace('\n', "\r\n")),
        ];
        for (what, src) in cases.drain(..) {
            assert!(check(&src).is_empty(), "{what}: {:?}", check(&src));
        }
        let mut invalid = wf_with_run("echo ").into_bytes();
        invalid.splice(invalid.len() - 1..invalid.len() - 1, [0xff, 0xfe]);
        assert!(check_invisible_characters(&invalid, &Config::default()).is_empty());
    }

    #[test]
    fn grouping() {
        // Adjacent characters are one finding with one fix
        let errs = check(&wf_with_run("echo a\u{200b}\u{200b}\u{202e}b"));
        assert_eq!(errs.len(), 1, "{errs:?}");
        assert!(errs[0].message.contains("3 invisible characters") && errs[0].end_column == errs[0].column + 3);
        let edits = &errs[0].fix.as_ref().unwrap().edits;
        assert!(edits.len() == 1 && edits[0].end - edits[0].start == 9, "{edits:?}");
        // A finding on every line
        let src = "on: push\njobs:\n  a:\n    runs-on: ubuntu-latest\n    steps:\n      - run: |\n          echo a\u{200b}\n          echo b\u{200b}\n";
        let lines: Vec<usize> = check(src).iter().map(|e| e.line).collect();
        assert_eq!(lines, [7, 8]);
        // Many characters are summarized
        let errs = check(&wf_with_run("echo \u{200b}\u{200b}\u{200b}\u{200b}\u{200b}"));
        assert!(errs.len() == 1 && errs[0].message.contains("and 2 more"), "{errs:?}");
    }

    #[test]
    fn crlf_and_positions() {
        let src = wf_with_run("echo \u{e9}\u{200b}").replace('\n', "\r\n");
        let errs = check(&src);
        assert!(errs.len() == 1 && errs[0].line == 6 && errs[0].column == 20, "{errs:?}");
        let f = fixed(&src, &errs);
        assert!(!f.contains('\u{200b}') && f.contains("\u{e9}\r\n"), "{f:?}");
    }

    #[test]
    fn bom_twice() {
        let errs = check(&format!("\u{feff}\u{feff}{}", wf_with_run("echo")));
        assert!(errs.len() == 1 && errs[0].line == 1, "{errs:?}");
    }

    #[test]
    fn other_files() {
        // A file which does not parse is still checked
        let errs = check("on: [push\n# \u{202e}\n");
        assert!(errs.len() == 1 && errs[0].line == 2, "{errs:?}");
        let dep = "version: 2\nupdates:\n  - package-ecosystem: \"github-actions\u{200b}\"\n    directory: \"/\"\n    schedule:\n      interval: weekly\n";
        let errs = check(dep);
        assert!(errs.len() == 1 && errs[0].line == 3, "{errs:?}");
        // The rule can be turned off
        let off = jactionlint_config::parse_config(b"rules:\n  invisible-characters: off\n").unwrap();
        assert!(check_invisible_characters(wf_with_run("echo \u{200b}").as_bytes(), &off).is_empty());
    }

    #[test]
    fn non_utf8_encodings() {
        let errs = check_invisible_characters(b"\xff\xfeo\x00n\x00", &Config::default());
        assert_eq!(errs.len(), 1);
        assert!(errs[0].message.starts_with("the file is encoded in UTF-16 (little endian), not in UTF-8"), "{errs:?}");
    }

    /// `TestNonUTF8EncodingIsOneFinding` of robustness_test.go: a file in another encoding is one finding on line 1,
    /// without a fix.
    #[test]
    fn non_utf8_encoding_is_one_finding() {
        let mut cfg = Config::default();
        cfg.profile = Some(jactionlint_config::registry::Profile::Default);
        let cases: [(&str, Vec<u8>); 4] = [
            ("UTF-16 (little endian)", [b"\xff\xfe".to_vec(), b"a\x00".repeat(50)].concat()),
            ("UTF-16 (big endian)", [b"\xfe\xff".to_vec(), b"\x00a".repeat(50)].concat()),
            ("UTF-32 (little endian)", [b"\xff\xfe\x00\x00".to_vec(), b"a\x00\x00\x00".repeat(50)].concat()),
            ("UTF-32 (big endian)", [b"\x00\x00\xfe\xff".to_vec(), b"\x00\x00\x00a".repeat(50)].concat()),
        ];
        for (enc, src) in cases {
            let errs = check_invisible_characters(&src, &cfg);
            assert!(
                errs.len() == 1 && errs[0].message.contains(enc) && errs[0].line == 1 && errs[0].fix.is_none(),
                "{enc}: want one finding without a fix, got {errs:?}"
            );
        }
        // A UTF-8 byte order mark is fine
        let errs = check_invisible_characters(b"\xef\xbb\xbfname: t\n", &cfg);
        assert!(errs.is_empty(), "a UTF-8 BOM is not reported: {errs:?}");
    }

    /// A variation selector next to a character that is no emoji hides in a script: the backtick and the caret are
    /// modifier symbols, the digits, "#" and "*" take the selector only in a keycap sequence.
    #[test]
    fn variation_selector_after_no_emoji() {
        for text in [
            "echo `\u{fe0f}",
            "echo ^\u{fe0e}",
            "echo 5\u{fe0f}",
            "echo #\u{fe0f}",
            "echo *\u{fe0f}",
            "echo \u{a8}\u{fe0f}",
            "echo a\u{200d}\u{1f525}",
        ] {
            assert!(!check(&wf_with_run(text)).is_empty(), "{text:?}");
        }
    }

    #[test]
    fn utf8_decoding_is_go_s() {
        assert_eq!(decode_last_rune(b"a\xe2\x80\x8b"), ('\u{200b}', 3));
        assert_eq!(decode_last_rune(b"a\x80"), (RUNE_ERROR, 1));
        assert_eq!(decode_last_rune(b"\xe2\x80"), (RUNE_ERROR, 1));
        assert_eq!(decode_rune(b"\xff"), (RUNE_ERROR, 1));
        assert_eq!(rune_count(b"a\xff\xe2\x80\x8b"), 3);
    }
    #[test]
    fn long_sequences_are_read_once() {
        // Each character of a sequence of joiners, direction marks or tags looked at all the others: 20,000 of them
        // took seconds.
        for seq in ["\u{200f}", "\u{200d}", "\u{e0041}"] {
            for (around, want) in [(("a", "b"), 1), (("\u{5d0}", "b"), usize::from(seq != "\u{200f}"))] {
                let src = format!("on: push\nname: {}{}{}\n", around.0, seq.repeat(20000), around.1);
                let start = std::time::Instant::now();
                let errs = check(&src);
                assert!(start.elapsed() < std::time::Duration::from_secs(5), "{seq:?}: {:?}", start.elapsed());
                assert_eq!(errs.len(), want, "{seq:?} after {:?}", around.0);
            }
        }
    }

    #[test]
    fn neighbors_agree_with_a_fresh_reading() {
        let parts = [
            "a",
            "\u{5d0}",
            "\u{928}",
            "\u{200d}",
            "\u{200c}",
            "\u{200e}",
            "\u{200f}",
            "\u{61c}",
            "\u{1f3f4}",
            "\u{e0067}",
            "\u{e007f}",
            "\u{1f468}",
            "\u{1f3fb}",
            "\u{fe0f}",
            "\u{200b}",
        ];
        // Every sequence of 4 parts
        let mut srcs = vec![String::new()];
        for _ in 0..4 {
            srcs = srcs.iter().flat_map(|s| parts.iter().map(move |p| format!("{s}{p}"))).collect();
        }
        for src in srcs {
            let b = src.as_bytes();
            let mut neighbors = Neighbors::default();
            for (i, r) in src.char_indices() {
                if is_invisible(r) {
                    let n = r.len_utf8();
                    assert_eq!(neighbors.legitimate(b, i, n, r), legitimate(b, i, n, r), "{src:?} at {i}");
                }
            }
        }
    }

    #[test]
    fn expression_state_agrees_with_inside_expression() {
        for src in ["a ${{ b }} c ${{ d", "${{{ }}}", "${{}}${{", "}} ${{ x }", "$${{ {{ }} ${", "${{ a }}}} b ${{"] {
            let b = src.as_bytes();
            let mut state = ExpressionState::default();
            for off in 0..=b.len() {
                assert_eq!(state.inside(b, off), inside_expression(b, off), "{src:?} at {off}");
            }
        }
    }

    #[test]
    fn long_keys_are_quoted_in_part() {
        // 10,000 findings in a 30 KB key quoted it whole in each message
        let key = "a\u{200b}".repeat(10000);
        for (src, place) in [
            (format!("on: push\n\"{key}\": x\n"), "the key \"a\\u200ba"),
            (format!("on: push\n{}: {key}\n", "k".repeat(40000)), "the value of \"kkkk"),
        ] {
            let errs = check(&src);
            assert_eq!(errs.len(), 10000);
            for e in &errs {
                assert!(
                    e.message.len() < 1000 && e.message.contains(place) && e.message.contains("\"...:"),
                    "{}",
                    e.message
                );
            }
        }
        let errs = check("on: push\nname: a\u{200b}b\n");
        assert!(errs[0].message.contains("in the value of \"name\":"), "{}", errs[0].message);
    }

    #[test]
    fn key_excerpt_is_the_one_of_the_whole_key() {
        let whole = |k: &[u8]| {
            let k = String::from_utf8_lossy(k);
            match k.char_indices().nth(KEY_EXCERPT) {
                Some((i, _)) => format!("{}...", go_quote(&k[..i])),
                None => go_quote(&k),
            }
        };
        for unit in [&b"a"[..], "\u{1f600}".as_bytes(), "\u{200b}".as_bytes(), b"\xff", b"\xf0\x9f\x98", b"\xe2\x80"] {
            for n in [0, 1, 39, 40, 41, 42, 100] {
                for tail in [&b""[..], b"\xf0\x9f", "\u{1f600}".as_bytes()] {
                    let k = [unit.repeat(n).as_slice(), tail].concat();
                    assert_eq!(quote_key(&k), whole(&k), "{k:?}");
                }
            }
        }
    }

    #[test]
    fn many_findings_in_a_long_key() {
        // Each finding in a key or its value decoded the whole key to quote 40 characters of it: 20,000 findings in
        // or after a 2 MB key took 10 seconds each
        let long = "k".repeat(2_000_000);
        let marks = "a\u{200b}".repeat(20000);
        for src in [format!("on: push\n\"{long}{marks}\": x\n"), format!("on: push\n{long}: {marks}\n")] {
            let start = std::time::Instant::now();
            let errs = check(&src);
            assert!(start.elapsed() < std::time::Duration::from_secs(5), "{:?}", start.elapsed());
            assert_eq!(errs.len(), 20000);
            assert!(
                errs.iter().all(|e| e.message.contains("\"kkkk") && e.message.contains("\"...:")),
                "{}",
                errs[0].message
            );
        }
    }

    #[test]
    fn long_block_key_with_many_lines() {
        // Each content line of a block scalar held its own copy of the key: a 1 MB key over 10,000 lines took 10 GB
        let src = format!("on: push\n\"{}\": |\n{}  a\u{200b}b\n", "k".repeat(1_000_000), "  x\n".repeat(10000));
        let start = std::time::Instant::now();
        let errs = check(&src);
        assert!(start.elapsed() < std::time::Duration::from_secs(5), "{:?}", start.elapsed());
        assert_eq!(errs.len(), 1);
        assert!(errs[0].message.contains("the value of \"kkkk"), "{}", errs[0].message);
        // Every line of the block names the key of the source, not a copy of it
        let lines: Vec<&[u8]> = src.as_bytes().split(|&b| b == b'\n').collect();
        let ctx = classify_lines(&lines);
        let key = &lines[1][1..1_000_001];
        assert_eq!(ctx.iter().filter(|c| c.in_block).count(), 10002);
        for c in ctx.iter().filter(|c| c.in_block) {
            assert_eq!((c.block.as_ptr(), c.block.len()), (key.as_ptr(), key.len()));
        }
    }

    #[test]
    fn many_findings_on_a_line() {
        // Each finding counted the characters of its line up to it, and read the file up to it for an expression:
        // 50,000 findings on one line took 19 seconds.
        for src in [
            format!("on: push # {}\n", "a\u{200b}".repeat(20000)),
            format!("on: push\nname: {}\n", "a\u{200b}".repeat(20000)),
            format!("on: push\nname: ${{{{ x }}}} {}\n", "a\u{200b}".repeat(20000)),
        ] {
            let start = std::time::Instant::now();
            let errs = check(&src);
            assert!(start.elapsed() < std::time::Duration::from_secs(5), "{:?}", start.elapsed());
            assert_eq!(errs.len(), 20000);
            let line = errs[0].line;
            let first = errs[0].column;
            for (k, e) in errs.iter().enumerate() {
                assert_eq!((e.line, e.column), (line, first + 2 * k));
            }
        }
    }
}
