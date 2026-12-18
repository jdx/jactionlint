//! The glob patterns of `paths` and of the `file` of `ignores`: a port of `ValidatePattern` and `MatchUnvalidated`
//! of github.com/bmatcuk/doublestar/v4 (v4.10.0) with `/` as the separator.
//!
//! `*` matches within a path segment, `**` as a whole segment matches any number of segments, `?` one character
//! but `/`, `[...]` a class (`[!...]` or `[^...]` negated), `{a,b}` alternatives and `\` escapes the next character.

/// Decodes the character at the byte offset like `utf8.DecodeRuneInString`: an invalid byte is U+FFFD of width 1, and
/// the end of the input is U+FFFD of width 0.
fn decode(b: &[u8], i: usize) -> (char, usize) {
    if i >= b.len() {
        return ('\u{fffd}', 0);
    }
    let max = (b.len() - i).min(4);
    for w in 1..=max {
        if let Ok(s) = std::str::from_utf8(&b[i..i + w])
            && let Some(c) = s.chars().next()
        {
            return (c, w);
        }
    }
    ('\u{fffd}', 1)
}

/// `ValidatePattern`: whether the pattern is well formed (classes and braces closed, no trailing backslash).
pub fn validate_pattern(s: &str) -> bool {
    let s = s.as_bytes();
    let l = s.len();
    let mut alt_depth = 0;
    let mut i = 0;
    'validate: while i < l {
        match s[i] {
            b'\\' => {
                i += 1;
                if i >= l {
                    return false;
                }
            }
            b'[' => {
                i += 1;
                if i >= l {
                    return false;
                }
                if s[i] == b'^' || s[i] == b'!' {
                    i += 1;
                }
                if i >= l || s[i] == b']' {
                    return false;
                }
                while i < l {
                    if s[i] == b'\\' {
                        i += 1;
                    } else if s[i] == b']' {
                        i += 1;
                        continue 'validate;
                    }
                    i += 1;
                }
                return false;
            }
            b'{' => alt_depth += 1,
            b'}' => {
                if alt_depth == 0 {
                    return false;
                }
                alt_depth -= 1;
            }
            _ => {}
        }
        i += 1;
    }
    alt_depth == 0
}

/// `MatchUnvalidated`: whether the path matches the pattern. A malformed pattern matches nothing it cannot read.
pub fn match_unvalidated(pattern: &str, name: &str) -> bool {
    let name = name.as_bytes();
    let mut work: Vec<Group> = Vec::new();
    let mut m = Match { pattern: pattern.as_bytes().to_vec(), bt: [-1; 4], pat_idx: 0, name_idx: 0 };
    loop {
        if do_match(m, name, &mut work) {
            return true;
        }
        m = loop {
            let Some(group) = work.last_mut() else { return false };
            let next = group.alts.next_pattern();
            let (bt, pat_idx, name_idx) = (group.bt, group.alts.before, group.name_idx);
            if group.alts.is_done() {
                work.pop();
            }
            if let Some(pattern) = next {
                break Match { pattern, bt, pat_idx, name_idx };
            }
        };
    }
}

const SEP: char = '/';

/// A call of doublestar's `doMatchWithSeparator`: the pattern, the backtracking points (`doublestarPatternBacktrack`,
/// `doublestarNameBacktrack`, `starPatternBacktrack`, `starNameBacktrack`) and where to start.
struct Match {
    pattern: Vec<u8>,
    bt: [isize; 4],
    pat_idx: usize,
    name_idx: usize,
}

/// An entry of the work list of [`match_unvalidated`]: the alternatives of a `{...}` not tried yet, with the
/// backtracking points and the name offset of the call that met the group.
struct Group {
    alts: Alts,
    bt: [isize; 4],
    name_idx: usize,
}

/// The alternatives of the `{...}` at `pattern[before..=closing]` from `next` on, made one at a time like doublestar
/// does, so that a group of thousands of alternatives costs one copy of the pattern at a time, not one each.
struct Alts {
    pattern: Vec<u8>,
    before: usize,
    closing: usize,
    /// The start of the next alternative, or `None` when all have been made.
    next: Option<usize>,
}

impl Alts {
    /// The alternatives of the group that opens at `pattern[before]`, or `None` when it is not closed.
    fn new(pattern: Vec<u8>, before: usize) -> Option<Alts> {
        let closing = index_matched_closing_alt(&pattern[before + 1..])? + before + 1;
        Some(Alts { pattern, before, closing, next: Some(before + 1) })
    }

    fn is_done(&self) -> bool {
        self.next.is_none()
    }

    /// The pattern with the group replaced by its next alternative.
    fn next_pattern(&mut self) -> Option<Vec<u8>> {
        let start = self.next?;
        let end = match index_next_alt(&self.pattern[start..self.closing]) {
            Some(comma) => {
                self.next = Some(start + comma + 1);
                start + comma
            }
            None => {
                self.next = None;
                self.closing
            }
        };
        let mut p = Vec::with_capacity(self.pattern.len());
        p.extend_from_slice(&self.pattern[..self.before]);
        p.extend_from_slice(&self.pattern[start..end]);
        p.extend_from_slice(&self.pattern[self.closing + 1..]);
        Some(p)
    }
}

/// `doMatchWithSeparator`. doublestar recurses into each alternative of a `{...}` in turn and matches when one of them
/// does; this pushes the group on `work`, for [`match_unvalidated`] to try its alternatives in the same order, and
/// returns false, so that a pattern of thousands of groups does not overflow the stack.
fn do_match(m: Match, name: &[u8], work: &mut Vec<Group>) -> bool {
    let Match {
        pattern: buf,
        bt: [mut ds_pat_bt, mut ds_name_bt, mut star_pat_bt, mut star_name_bt],
        mut pat_idx,
        mut name_idx,
    } = m;
    let pattern = &buf[..];
    let pat_len = pattern.len();
    let name_len = name.len();
    let mut start_of_segment = true;
    'outer: while name_idx < name_len {
        if pat_idx < pat_len {
            match pattern[pat_idx] {
                b'*' => {
                    pat_idx += 1;
                    if pat_idx < pat_len && pattern[pat_idx] == b'*' {
                        pat_idx += 1;
                        if start_of_segment {
                            if pat_idx >= pat_len {
                                return true;
                            }
                            let (pr, prl) = decode(pattern, pat_idx);
                            if pr == SEP {
                                pat_idx += prl;
                                ds_pat_bt = pat_idx as isize;
                                ds_name_bt = name_idx as isize;
                                star_pat_bt = -1;
                                star_name_bt = -1;
                                continue;
                            }
                        }
                    }
                    start_of_segment = false;
                    star_pat_bt = pat_idx as isize;
                    star_name_bt = name_idx as isize;
                    continue;
                }
                b'?' => {
                    start_of_segment = false;
                    let (nr, nrl) = decode(name, name_idx);
                    if nr != SEP {
                        pat_idx += 1;
                        name_idx += nrl;
                        continue;
                    }
                }
                b'[' => {
                    start_of_segment = false;
                    pat_idx += 1;
                    if pat_idx >= pat_len {
                        return false;
                    }
                    let (nr, nrl) = decode(name, name_idx);
                    let mut matched = false;
                    let negate = pattern[pat_idx] == b'!' || pattern[pat_idx] == b'^';
                    if negate {
                        pat_idx += 1;
                    }
                    if pat_idx >= pat_len || pattern[pat_idx] == b']' {
                        return false;
                    }
                    let mut last: Option<char> = None;
                    while pat_idx < pat_len && pattern[pat_idx] != b']' {
                        let (mut pr, prl) = decode(pattern, pat_idx);
                        pat_idx += prl;
                        if let Some(lo) = last
                            && pr == '-'
                            && pat_idx < pat_len
                            && pattern[pat_idx] != b']'
                        {
                            if pattern[pat_idx] == b'\\' {
                                pat_idx += 1;
                            }
                            let (hi, hil) = decode(pattern, pat_idx);
                            pat_idx += hil;
                            if lo <= nr && nr <= hi {
                                matched = true;
                                break;
                            }
                            last = None;
                            continue;
                        }
                        if pr == '\\' {
                            let (r, rl) = decode(pattern, pat_idx);
                            pr = r;
                            pat_idx += rl;
                        }
                        if pr == nr {
                            matched = true;
                            break;
                        }
                        last = Some(pr);
                    }
                    if matched == negate {
                        if pat_idx >= pat_len {
                            return false;
                        }
                    } else {
                        let Some(closing) = index_unescaped_byte(&pattern[pat_idx..], b']') else { return false };
                        pat_idx += closing + 1;
                        name_idx += nrl;
                        continue;
                    }
                }
                b'{' => {
                    let bt = [ds_pat_bt, ds_name_bt, star_pat_bt, star_name_bt];
                    let Some(alts) = Alts::new(buf, pat_idx) else { return false };
                    work.push(Group { alts, bt, name_idx });
                    return false;
                }
                c => {
                    if c == b'\\' {
                        pat_idx += 1;
                        if pat_idx >= pat_len {
                            return false;
                        }
                    }
                    let (pr, prl) = decode(pattern, pat_idx);
                    let (nr, nrl) = decode(name, name_idx);
                    // A mismatch backtracks below (Go steps back over the backslash, which only matters to the
                    // validation of the rest, which MatchUnvalidated skips)
                    if pr == nr {
                        pat_idx += prl;
                        name_idx += nrl;
                        start_of_segment = pr == SEP;
                        continue;
                    }
                }
            }
        }

        if star_pat_bt >= 0 {
            let (nr, nrl) = decode(name, star_name_bt as usize);
            if nr != SEP {
                star_name_bt += nrl as isize;
                pat_idx = star_pat_bt as usize;
                name_idx = star_name_bt as usize;
                start_of_segment = false;
                continue;
            }
        }

        if ds_pat_bt >= 0 {
            name_idx = ds_name_bt as usize;
            while name_idx < name_len {
                let (nr, nrl) = decode(name, name_idx);
                name_idx += nrl;
                if nr == SEP {
                    ds_name_bt = name_idx as isize;
                    pat_idx = ds_pat_bt as usize;
                    start_of_segment = true;
                    continue 'outer;
                }
            }
        }
        return false;
    }
    is_zero_length_pattern(&pattern[pat_idx.min(pat_len)..])
}

/// `isZeroLengthPattern`, with the alternatives of a leading `{...}` tried from a list instead of by recursion.
fn is_zero_length_pattern(pattern: &[u8]) -> bool {
    let mut work: Vec<Alts> = Vec::new();
    let mut pattern = pattern.to_vec();
    loop {
        if is_zero_length_pattern_one(&pattern) {
            return true;
        }
        if pattern.first() == Some(&b'{') {
            work.extend(Alts::new(pattern, 0));
        }
        pattern = loop {
            let Some(alts) = work.last_mut() else { return false };
            let next = alts.next_pattern();
            if alts.is_done() {
                work.pop();
            }
            if let Some(p) = next {
                break p;
            }
        };
    }
}

/// One call of `isZeroLengthPattern` but for a leading `{...}`, whose alternatives [`is_zero_length_pattern`] tries.
fn is_zero_length_pattern_one(pattern: &[u8]) -> bool {
    let sep = b'/';
    match pattern.len() {
        0 => return true,
        1 if pattern == b"*" => return true,
        2 if pattern == b"**" => return true,
        3 if (&pattern[1..] == b"**" && pattern[0] == sep) || (&pattern[..2] == b"**" && pattern[2] == sep) => {
            return true;
        }
        4 if &pattern[1..3] == b"**" && pattern[0] == sep && pattern[3] == sep => return true,
        _ => {}
    }
    false
}

fn index_unescaped_byte(s: &[u8], c: u8) -> Option<usize> {
    let mut i = 0;
    while i < s.len() {
        if s[i] == b'\\' {
            i += 1;
        } else if s[i] == c {
            return Some(i);
        }
        i += 1;
    }
    None
}

fn index_matched_closing_alt(s: &[u8]) -> Option<usize> {
    let mut alts = 1;
    let mut i = 0;
    while i < s.len() {
        match s[i] {
            b'\\' => i += 1,
            b'{' => alts += 1,
            b'}' => {
                alts -= 1;
                if alts == 0 {
                    return Some(i);
                }
            }
            _ => {}
        }
        i += 1;
    }
    None
}

fn index_next_alt(s: &[u8]) -> Option<usize> {
    let mut alts = 1;
    let mut i = 0;
    while i < s.len() {
        match s[i] {
            b'\\' => i += 1,
            b'{' => alts += 1,
            b'}' => alts -= 1,
            b',' if alts == 1 => return Some(i),
            _ => {}
        }
        i += 1;
    }
    None
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn validate() {
        for (p, ok) in [
            ("*.yml", true),
            ("[", false),
            ("[]", false),
            ("[!]", false),
            ("[a]", true),
            ("a\\", false),
            ("{a,b}", true),
            ("{a", false),
            ("a}", false),
            ("**/x", true),
        ] {
            assert_eq!(validate_pattern(p), ok, "{p}");
        }
    }

    #[test]
    fn matching() {
        // Cases from doublestar_test.go
        for (p, n, ok) in [
            ("*", "", true),
            ("*", "/", false),
            ("/*", "/", true),
            ("/*", "/debug/", false),
            ("/*", "//", false),
            ("abc", "abc", true),
            ("*", "abc", true),
            ("*c", "abc", true),
            ("*/", "a/", true),
            ("a*", "a", true),
            ("a*", "abc", true),
            ("a*", "ab/c", false),
            ("a*/b", "abc/b", true),
            ("a*/b", "a/c/b", false),
            ("a*/c/", "a/b", false),
            ("a*b*c*d*e*", "axbxcxdxe", true),
            ("a*b*c*d*e*/f", "axbxcxdxe/f", true),
            ("a*b*c*d*e*/f", "axbxcxdxexxx/f", true),
            ("a*b*c*d*e*/f", "axbxcxdxe/xxx/f", false),
            ("a*b*c*d*e*/f", "axbxcxdxexxx/fff", false),
            ("a*b?c*x", "abxbbxdbxebxczzx", true),
            ("a*b?c*x", "abxbbxdbxebxczzy", false),
            ("ab[c]", "abc", true),
            ("ab[b-d]", "abc", true),
            ("ab[e-g]", "abc", false),
            ("ab[^c]", "abc", false),
            ("ab[^b-d]", "abc", false),
            ("ab[^e-g]", "abc", true),
            ("a\\*b", "ab", false),
            ("a?b", "a☺b", true),
            ("a[^a]b", "a☺b", true),
            ("a[!a]b", "a☺b", true),
            ("a???b", "a☺b", false),
            ("a[^a][^a][^a]b", "a☺b", false),
            ("[a-ζ]*", "α", true),
            ("*[a-ζ]", "A", false),
            ("a?b", "a/b", false),
            ("a*b", "a/b", false),
            ("[\\]a]", "]", true),
            ("[\\-]", "-", true),
            ("[x\\-]", "x", true),
            ("[x\\-]", "-", true),
            ("[x\\-]", "z", false),
            ("[\\-x]", "x", true),
            ("[\\-x]", "-", true),
            ("[\\-x]", "a", false),
            ("**", "", true),
            ("a/**", "a", true),
            ("a/**", "a/", true),
            ("a/**", "a/b", true),
            ("a/**", "a/b/c", true),
            ("**/c", "c", true),
            ("**/c", "b/c", true),
            ("**/c", "a/b/c", true),
            ("**/c", "a/b", false),
            ("**/c", "abcd", false),
            ("**/c", "a/abc", false),
            ("a/**/b", "a/b", true),
            ("a/**/c", "a/b/c", true),
            ("a/**/d", "a/b/c/d", true),
            ("a/\\**", "a/b/c", false),
            ("a/\\[*\\]", "a/bc", false),
            ("ab{c,d}", "abc", true),
            ("ab{c,d,*}", "abcde", true),
            ("ab{c,d}[", "abcd", false),
            ("a{,bc}", "a", true),
            ("a{,bc}", "abc", true),
            ("a/{b/c,c/b}", "a/b/c", true),
            ("a/{b/c,c/b}", "a/c/b", true),
            ("{a/{b,c},abc}", "a/b", true),
            ("{a/{b,c},abc}", "a/c", true),
            ("{a/{b,c},abc}", "abc", true),
            ("{a/{b,c},abc}", "a/b/c", false),
            ("{a/ab*}", "a/abc", true),
            ("{a/*}", "a/b", true),
            ("{a/abc}", "a/abc", true),
            ("{a/b,a/c}", "a/c", true),
            ("abc/**", "abc/b", true),
            ("**/abc", "abc", true),
            ("abc**", "abc/b", false),
            ("**/*.txt", "abc/【test】.txt", true),
            ("**/【*", "abc/【test】.txt", true),
            ("broken-symlink", "broken-symlink", true),
            (".github/workflows/*.yml", ".github/workflows/ci.yml", true),
            ("**/*.yaml", ".github/workflows/x/ci.yaml", true),
        ] {
            assert_eq!(match_unvalidated(p, n), ok, "{p} {n}");
        }
    }

    /// doublestar recurses once for each `{...}`, which Go's growing stack allows: thousands of groups must not
    /// overflow the stack, before a path or after it.
    #[test]
    fn many_brace_groups() {
        std::thread::Builder::new()
            .stack_size(256 * 1024)
            .spawn(|| {
                let groups = "{}".repeat(10_000);
                let p = format!("{groups}.github/workflows/*.yml");
                assert!(validate_pattern(&p));
                assert!(match_unvalidated(&p, ".github/workflows/ci.yml"));
                assert!(!match_unvalidated(&p, ".github/workflows/ci.yaml"));
                let p = format!(".github/workflows/*.yml{groups}");
                assert!(match_unvalidated(&p, ".github/workflows/ci.yml"));
                let p = format!(".github/{{a,b,workflows/{{x,*.yml}}}}{}", "{,}".repeat(10_000));
                assert!(match_unvalidated(&p, ".github/workflows/ci.yml"));
            })
            .unwrap()
            .join()
            .unwrap();
    }

    /// doublestar makes the alternatives of a group one at a time and stops at the first that matches: a group of
    /// thousands of alternatives before a long rest of the pattern must not hold a copy of the pattern for each.
    #[test]
    fn many_alternatives_made_one_at_a_time() {
        let rest = "x".repeat(10_000);
        let p = format!("{{{}}}{rest}", ",".repeat(10_000));
        let mut work = Vec::new();
        let m = Match { pattern: p.clone().into_bytes(), bt: [-1; 4], pat_idx: 0, name_idx: 0 };
        assert!(!do_match(m, rest.as_bytes(), &mut work));
        assert_eq!(work.len(), 1);
        assert_eq!(work[0].alts.next, Some(1));
        assert!(match_unvalidated(&p, &rest));
        // The last alternative is still tried
        let p = format!("{{{}y}}{rest}", ",".repeat(10_000));
        assert!(match_unvalidated(&p, &format!("y{rest}")));
        assert!(!match_unvalidated(&p, &format!("z{rest}")));
        // and so are those of a group with nothing left of the path
        let p = format!("{rest}{{{}a,**}}", "a,".repeat(10_000));
        assert!(match_unvalidated(&p, &rest));
        assert!(!match_unvalidated(&format!("{rest}{{{}a,b}}", "a,".repeat(10_000)), &rest));
    }
}
