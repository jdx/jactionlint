//! The formatting and number parsing of the Go standard library which messages of the Go implementation show, so
//! that the port words them byte for byte: `%q` (`strconv.Quote`), `%v` of a float, and the errors of
//! `strconv.Atoi` and `strconv.ParseFloat`.

use std::fmt::Write;

use unicode_general_category::get_general_category;

/// Whether Go prints the character as is in a quoted string (`strconv.IsPrint`): letters, marks, numbers,
/// punctuation, symbols and the ASCII space.
pub fn go_is_print(c: char) -> bool {
    if c == ' ' {
        return true;
    }
    matches!(get_general_category(c).abbreviation().as_bytes()[0], b'L' | b'M' | b'N' | b'P' | b'S')
}

/// `strconv.Quote`, which `%q` of a string uses.
pub fn go_quote(s: &str) -> String {
    let mut b = String::with_capacity(s.len() + 2);
    b.push('"');
    for c in s.chars() {
        match c {
            '"' => b.push_str("\\\""),
            '\\' => b.push_str("\\\\"),
            '\u{07}' => b.push_str("\\a"),
            '\u{08}' => b.push_str("\\b"),
            '\u{0c}' => b.push_str("\\f"),
            '\n' => b.push_str("\\n"),
            '\r' => b.push_str("\\r"),
            '\t' => b.push_str("\\t"),
            '\u{0b}' => b.push_str("\\v"),
            c if go_is_print(c) => b.push(c),
            c if (c as u32) < 0x20 || c == '\u{7f}' => {
                let _ = write!(b, "\\x{:02x}", c as u32);
            }
            c if (c as u32) < 0x10000 => {
                let _ = write!(b, "\\u{:04x}", c as u32);
            }
            c => {
                let _ = write!(b, "\\U{:08x}", c as u32);
            }
        }
    }
    b.push('"');
    b
}

/// `%q` of a byte slice: `strconv.Quote` of the bytes, where a byte which does not start a valid UTF-8 sequence is
/// written `\x..`.
pub fn go_quote_bytes(b: &[u8]) -> String {
    let mut out = String::with_capacity(b.len() + 2);
    out.push('"');
    for chunk in b.utf8_chunks() {
        let q = go_quote(chunk.valid());
        out.push_str(&q[1..q.len() - 1]);
        for x in chunk.invalid() {
            let _ = write!(out, "\\x{x:02x}");
        }
    }
    out.push('"');
    out
}

/// `strings.ToLower`, which maps each character by itself with the simple case mapping of Unicode. `str::to_lowercase`
/// differs on 'İ' (one character in Go) and on a final 'Σ' (always 'σ' in Go).
pub fn go_to_lower(s: &str) -> String {
    s.chars()
        .map(|c| {
            let mut l = c.to_lowercase();
            match (l.next(), l.next()) {
                (Some(l), None) => l,
                _ if c == '\u{130}' => 'i',
                _ => c,
            }
        })
        .collect()
}

/// `strings.ToUpper`, which maps each character by itself with the simple case mapping of Unicode. `str::to_uppercase`
/// makes several characters of some (`ß` is `SS`), which Go keeps.
pub fn go_to_upper(s: &str) -> String {
    s.chars()
        .map(|c| {
            let mut u = c.to_uppercase();
            match (u.next(), u.next()) {
                (Some(u), None) => u,
                _ => c,
            }
        })
        .collect()
}

/// `%v` of a slice of strings in Go: `[a b c]`.
pub fn go_string_slice(ss: &[impl AsRef<str>]) -> String {
    let v: Vec<&str> = ss.iter().map(AsRef::as_ref).collect();
    format!("[{}]", v.join(" "))
}

/// `strconv.Atoi`. The error is the text of the `*strconv.NumError`.
pub fn go_atoi(s: &str) -> Result<i64, String> {
    let syntax = || format!("strconv.Atoi: parsing {}: invalid syntax", go_quote(s));
    let range = || format!("strconv.Atoi: parsing {}: value out of range", go_quote(s));
    let (neg, digits) = match s.as_bytes().first() {
        Some(b'+') => (false, &s[1..]),
        Some(b'-') => (true, &s[1..]),
        _ => (false, s),
    };
    // Below 19 bytes the value fits, and only the syntax is checked
    if (1..19).contains(&s.len()) {
        if digits.is_empty() || !digits.bytes().all(|b| b.is_ascii_digit()) {
            return Err(syntax());
        }
        let v: i64 = digits.bytes().fold(0, |v, b| v * 10 + i64::from(b - b'0'));
        return Ok(if neg { -v } else { v });
    }
    // `ParseInt(s, 10, 64)`: the digits are read in order, and an overflow is reported where it happens, before a
    // later character that is not a digit
    if digits.is_empty() {
        return Err(syntax());
    }
    let mut v: u64 = 0;
    for b in digits.bytes() {
        if !b.is_ascii_digit() {
            return Err(syntax());
        }
        v = v.checked_mul(10).and_then(|v| v.checked_add(u64::from(b - b'0'))).ok_or_else(range)?;
    }
    let limit = if neg { i64::MAX as u64 + 1 } else { i64::MAX as u64 };
    if v > limit {
        return Err(range());
    }
    Ok(if neg { (v as i64).wrapping_neg() } else { v as i64 })
}

/// `strconv.ParseInt(s, 0, 64)`: an integer with an optional sign and base prefix, and underscores after a prefix.
pub fn go_parse_int(s: &str) -> Result<i64, String> {
    let syntax = || format!("strconv.ParseInt: parsing {}: invalid syntax", go_quote(s));
    let range = || format!("strconv.ParseInt: parsing {}: value out of range", go_quote(s));
    let (neg, body) = match s.as_bytes().first() {
        Some(b'-') => (true, &s[1..]),
        Some(b'+') => (false, &s[1..]),
        _ => (false, s),
    };
    if body.is_empty() {
        return Err(syntax());
    }
    let lower = body.to_ascii_lowercase();
    let (base, digits, prefixed) = if let Some(d) = lower.strip_prefix("0x") {
        (16, d.to_string(), true)
    } else if let Some(d) = lower.strip_prefix("0o") {
        (8, d.to_string(), true)
    } else if let Some(d) = lower.strip_prefix("0b") {
        (2, d.to_string(), true)
    } else if lower.len() > 1 && lower.starts_with('0') {
        (8, lower[1..].to_string(), true)
    } else {
        (10, lower.clone(), false)
    };
    if digits.contains('_') && !prefixed {
        return Err(syntax());
    }
    // Underscores only between digits or after the prefix
    let mut last_us = base == 10;
    let mut v: u64 = 0;
    let mut any = false;
    for c in digits.chars() {
        if c == '_' {
            if last_us {
                return Err(syntax());
            }
            last_us = true;
            continue;
        }
        last_us = false;
        let d = c.to_digit(base).ok_or_else(syntax)?;
        any = true;
        v = v.checked_mul(u64::from(base)).and_then(|v| v.checked_add(u64::from(d))).ok_or_else(range)?;
    }
    if (!any && !(base == 8 && !lower.starts_with("0o"))) || last_us && digits.ends_with('_') {
        return Err(syntax());
    }
    let limit = if neg { 1u64 << 63 } else { (1u64 << 63) - 1 };
    if v > limit {
        return Err(range());
    }
    Ok(if neg { (v as i64).wrapping_neg() } else { v as i64 })
}

/// `strconv.ParseFloat(s, 64)`. The error is the text of the `*strconv.NumError`.
pub fn go_parse_float(s: &str) -> Result<f64, String> {
    let syntax = || format!("strconv.ParseFloat: parsing {}: invalid syntax", go_quote(s));
    if let Some(f) = special_float(s) {
        return Ok(f);
    }
    let Some(lit) = read_float(s) else { return Err(syntax()) };
    let f = match lit {
        FloatLit::Decimal { neg, int, frac, exp } => {
            let text = format!(
                "{}{}.{}e{}",
                if neg { "-" } else { "" },
                if int.is_empty() { "0" } else { &int },
                if frac.is_empty() { "0" } else { &frac },
                exp
            );
            text.parse::<f64>().map_err(|_| syntax())?
        }
        FloatLit::Hex { neg, mantissa, exp } => {
            let f = hex_float(&mantissa, exp);
            if neg { -f } else { f }
        }
    };
    if f.is_infinite() {
        return Err(format!("strconv.ParseFloat: parsing {}: value out of range", go_quote(s)));
    }
    Ok(f)
}

/// The value of the hexadecimal digits as an integer times 2^`exp`, rounded once to the nearest `f64` (ties to even),
/// like `atofHex` in strconv/atof.go. It is infinite when the value is too large; a value too small rounds to zero.
fn hex_float(digits: &str, exp: i64) -> f64 {
    // The digits beyond what fits in the mantissa only matter as a sticky bit for the rounding
    let mut m: u64 = 0;
    let mut e = exp;
    let mut sticky = false;
    for d in digits.chars().filter_map(|c| c.to_digit(16)) {
        if m >> 60 == 0 {
            m = m * 16 + u64::from(d);
        } else {
            sticky |= d != 0;
            e += 4;
        }
    }
    if m == 0 {
        return 0.0;
    }
    let bits = i64::from(64 - m.leading_zeros());
    // The exponent of the last bit kept: 53 significant bits, but not below the smallest subnormal
    let mut q = (e + bits - 53).max(-1074);
    let shift = q - e;
    let mut mant: u64 = if shift <= 0 {
        m << -shift
    } else if shift >= 128 {
        0
    } else {
        let wide = u128::from(m);
        let kept = (wide >> shift) as u64;
        let rest = wide & ((1u128 << shift) - 1);
        let half = 1u128 << (shift - 1);
        let up = rest > half || (rest == half && (sticky || kept & 1 == 1));
        kept + u64::from(up)
    };
    if mant == 1 << 53 {
        mant >>= 1;
        q += 1;
    }
    if q + i64::from(64 - mant.leading_zeros()) - 1 > 1023 {
        return f64::INFINITY;
    }
    // Scale by exact powers of two, so that only the rounding above happens
    let mut f = mant as f64;
    while q > 1000 {
        f *= pow2(1000);
        q -= 1000;
    }
    while q < -1000 {
        f *= pow2(-1000);
        q += 1000;
    }
    f * pow2(q as i32)
}

/// 2^`k` for a normal exponent `k` in [-1022, 1023].
fn pow2(k: i32) -> f64 {
    f64::from_bits(((k + 1023) as u64) << 52)
}

/// `special` in strconv/atof.go: signed infinities and an unsigned NaN, in any case.
fn special_float(s: &str) -> Option<f64> {
    let lower = s.to_ascii_lowercase();
    let (sign, rest) = match lower.as_bytes().first() {
        Some(b'+') => (1.0, &lower[1..]),
        Some(b'-') => (-1.0, &lower[1..]),
        _ => {
            if lower == "nan" {
                return Some(f64::NAN);
            }
            (1.0, lower.as_str())
        }
    };
    if rest == "inf" || rest == "infinity" { Some(sign * f64::INFINITY) } else { None }
}

enum FloatLit {
    /// The digits before and after the point, without underscores, and the exponent.
    Decimal { neg: bool, int: String, frac: String, exp: i64 },
    /// The hexadecimal digits of the mantissa and the binary exponent which applies to them as an integer.
    Hex { neg: bool, mantissa: String, exp: i64 },
}

/// `readFloat` in strconv/atof.go, which must read the whole string.
fn read_float(s: &str) -> Option<FloatLit> {
    let b = s.as_bytes();
    let mut i = 0;
    let mut neg = false;
    match b.first()? {
        b'+' => i += 1,
        b'-' => {
            neg = true;
            i += 1;
        }
        _ => {}
    }
    let mut hex = false;
    if i + 2 < b.len() && b[i] == b'0' && b[i + 1].eq_ignore_ascii_case(&b'x') {
        hex = true;
        i += 2;
    }
    let mut underscores = false;
    let mut sawdot = false;
    let mut sawdigits = false;
    let mut int = String::new();
    let mut frac = String::new();
    while i < b.len() {
        let c = b[i];
        if c == b'_' {
            underscores = true;
        } else if c == b'.' {
            if sawdot {
                break;
            }
            sawdot = true;
        } else if c.is_ascii_digit() || (hex && c.is_ascii_hexdigit()) {
            sawdigits = true;
            if sawdot { frac.push(c as char) } else { int.push(c as char) }
        } else {
            break;
        }
        i += 1;
    }
    if !sawdigits {
        return None;
    }
    let exp_char = if hex { b'p' } else { b'e' };
    let mut exp: i64 = 0;
    if i < b.len() && b[i].to_ascii_lowercase() == exp_char {
        i += 1;
        let mut esign = 1;
        match b.get(i) {
            Some(b'+') => i += 1,
            Some(b'-') => {
                esign = -1;
                i += 1;
            }
            _ => {}
        }
        if !b.get(i).is_some_and(u8::is_ascii_digit) {
            return None;
        }
        while i < b.len() && (b[i].is_ascii_digit() || b[i] == b'_') {
            if b[i] == b'_' {
                underscores = true;
            } else if exp < 1_000_000 {
                exp = exp * 10 + i64::from(b[i] - b'0');
            }
            i += 1;
        }
        exp *= esign;
    } else if hex {
        // A hexadecimal mantissa requires an exponent
        return None;
    }
    if underscores && !underscore_ok(&s[..i]) {
        return None;
    }
    if i != b.len() {
        return None;
    }
    Some(if hex {
        let e = exp - 4 * frac.len() as i64;
        FloatLit::Hex { neg, mantissa: int + &frac, exp: e }
    } else {
        FloatLit::Decimal { neg, int, frac, exp }
    })
}

/// `underscoreOK` in strconv/atoi.go: underscores only separate digits, or follow a base prefix.
fn underscore_ok(s: &str) -> bool {
    let mut b = s.as_bytes();
    if let Some(b'+' | b'-') = b.first() {
        b = &b[1..];
    }
    // '^' is the start, '0' a digit or a base prefix, '_' an underscore and '!' anything else
    let mut saw = b'^';
    let mut i = 0;
    let mut hex = false;
    if b.len() >= 2 && b[0] == b'0' && matches!(b[1].to_ascii_lowercase(), b'b' | b'o' | b'x') {
        i = 2;
        saw = b'0';
        hex = b[1].eq_ignore_ascii_case(&b'x');
    }
    while i < b.len() {
        let c = b[i];
        if c.is_ascii_digit() || (hex && c.is_ascii_hexdigit()) {
            saw = b'0';
        } else if c == b'_' {
            if saw != b'0' {
                return false;
            }
            saw = b'_';
        } else {
            if saw == b'_' {
                return false;
            }
            saw = b'!';
        }
        i += 1;
    }
    saw != b'_'
}

/// The shortest decimal digits that read back as `f` (positive and finite), and the exponent of the first digit.
///
/// When two candidates are equally close to `f`, Go (`ryuFtoaShortest`) takes the one with the even last digit, while
/// Rust rounds up: 1000000000000000.25 is `1.0000000000000002e+15` in Go and `...03e+15` in Rust. The exact digits of
/// `f` show such a tie, and the even neighbour is taken when it reads back as `f` too.
pub fn shortest_digits(f: f64) -> (String, i64) {
    let split = |e: &str| {
        let (mant, exp) = e.split_once('e').unwrap_or((e, "0"));
        (mant.chars().filter(char::is_ascii_digit).collect::<String>(), exp.parse::<i64>().unwrap_or(0))
    };
    let (digits, exp) = split(&format!("{f:e}"));
    let last = digits.as_bytes()[digits.len() - 1] - b'0';
    if last.is_multiple_of(2) {
        return (digits, exp);
    }
    // A double has at most 767 significant digits, so this is its exact value
    let (exact, exact_exp) = split(&format!("{f:.800e}"));
    if exact_exp != exp {
        return (digits, exp);
    }
    let n = digits.len();
    let (head, tail) = exact.split_at(n);
    let half = tail.strip_prefix('5').is_some_and(|rest| rest.bytes().all(|b| b == b'0'));
    if !half {
        return (digits, exp);
    }
    // `f` is halfway between `head` and `head` + 1 in the last digit; Rust took one, the even one is the other
    let neighbour = if head == digits { add_one(head) } else { Some(head.to_string()) };
    match neighbour {
        Some(even) if even.len() == n && format!("{}.{}e{exp}", &even[..1], &even[1..]).parse::<f64>() == Ok(f) => {
            (even.trim_end_matches('0').to_string(), exp)
        }
        _ => (digits, exp),
    }
}

/// The decimal digits plus one in the last digit, or None when that carries into a new digit.
fn add_one(digits: &str) -> Option<String> {
    let mut b = digits.as_bytes().to_vec();
    for d in b.iter_mut().rev() {
        if *d == b'9' {
            *d = b'0';
        } else {
            *d += 1;
            return String::from_utf8(b).ok();
        }
    }
    None
}

/// `%v` of a float64 in Go, which is `%g` with the shortest representation: `-1.5`, `-1e+06`, `-1e-05`.
pub fn go_format_float(f: f64) -> String {
    if f.is_nan() {
        return "NaN".to_string();
    }
    if f.is_infinite() {
        return if f > 0.0 { "+Inf" } else { "-Inf" }.to_string();
    }
    let sign = if f.is_sign_negative() { "-" } else { "" };
    if f == 0.0 {
        return format!("{sign}0");
    }
    // The shortest digits which read back as the same float, and the exponent of the first one
    let (digits, exp) = shortest_digits(f.abs());
    let nd = digits.len() as i64;
    let dp = exp + 1;
    // The precision of the shortest representation is taken as 6 for this decision, like strconv does
    if !(-4..6).contains(&exp) {
        // %e with as many digits as needed and at least two digits of exponent
        let mut s = String::from(sign);
        s.push_str(&digits[..1]);
        if digits.len() > 1 {
            s.push('.');
            s.push_str(&digits[1..]);
        }
        let _ = write!(s, "e{}{:02}", if exp < 0 { '-' } else { '+' }, exp.abs());
        return s;
    }
    let mut s = String::from(sign);
    if dp <= 0 {
        s.push_str("0.");
        s.push_str(&"0".repeat((-dp) as usize));
        s.push_str(&digits);
    } else if dp >= nd {
        s.push_str(&digits);
        s.push_str(&"0".repeat((dp - nd) as usize));
    } else {
        s.push_str(&digits[..dp as usize]);
        s.push('.');
        s.push_str(&digits[dp as usize..]);
    }
    s
}

/// `strconv.QuoteRune`, which `%q` of a rune uses: in single quotes, with the escapes of `go_quote`.
pub fn go_quote_rune(r: char) -> String {
    match r {
        '\'' => "'\\''".to_string(),
        '"' => "'\"'".to_string(),
        _ => {
            let q = go_quote(&r.to_string());
            format!("'{}'", &q[1..q.len() - 1])
        }
    }
}

/// The strings quoted with `%q` and joined with ", " (`quotes` in quotes.go).
pub fn quotes<S: AsRef<str>>(ss: &[S]) -> String {
    let mut b = String::new();
    for (i, s) in ss.iter().enumerate() {
        if i > 0 {
            b.push_str(", ");
        }
        b.push_str(&go_quote(s.as_ref()));
    }
    b
}

/// The strings sorted byte-wise (as `sort.Strings`), quoted and joined (`sortedQuotes` in quotes.go).
pub fn sorted_quotes<S: AsRef<str>>(ss: &[S]) -> String {
    let mut v: Vec<&str> = ss.iter().map(AsRef::as_ref).collect();
    v.sort_unstable();
    quotes(&v)
}

/// `strings.EqualFold`: equal under simple Unicode case folding.
pub fn go_equal_fold(a: &str, b: &str) -> bool {
    if a.is_ascii() && b.is_ascii() {
        return a.eq_ignore_ascii_case(b);
    }
    let fold = |c: char| {
        let c = c as u32;
        match crate::fold_table::SIMPLE_FOLD_MIN.binary_search_by_key(&c, |&(r, _)| r) {
            Ok(i) => crate::fold_table::SIMPLE_FOLD_MIN[i].1,
            Err(_) => c,
        }
    };
    let (mut ai, mut bi) = (a.chars(), b.chars());
    loop {
        match (ai.next(), bi.next()) {
            (None, None) => return true,
            (Some(x), Some(y)) if fold(x) == fold(y) => {}
            _ => return false,
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn parse_int_base_0() {
        assert_eq!(go_parse_int("0x10"), Ok(16));
        assert_eq!(go_parse_int("010"), Ok(8));
        assert_eq!(go_parse_int("-5"), Ok(-5));
        assert!(go_parse_int("1_0").is_err());
    }

    #[test]
    fn quote_like_go() {
        assert_eq!(go_quote("foo"), r#""foo""#);
        assert_eq!(
            go_quote(
                "a\u{0}b\u{7f}\u{a0}\u{200b}😀é\t\"\\\u{7}\u{b}\u{c}\u{2028}\u{ad}\u{e0001}\u{378}\u{10ffff}\u{3000} ~"
            ),
            r#""a\x00b\x7f%u00a0%u200b😀é\t\"\\\a\v\f%u2028%u00ad\U000e0001%u0378\U0010ffff%u3000 ~""#
                .replace("%u", "\\u")
        );
    }

    #[test]
    fn atoi_like_go() {
        assert_eq!(go_atoi("12"), Ok(12));
        assert_eq!(go_atoi("+12"), Ok(12));
        assert_eq!(go_atoi("-9223372036854775808"), Ok(i64::MIN));
        for (s, e) in [
            ("1_000", r#"strconv.Atoi: parsing "1_000": invalid syntax"#),
            ("0x1F", r#"strconv.Atoi: parsing "0x1F": invalid syntax"#),
            ("", r#"strconv.Atoi: parsing "": invalid syntax"#),
            ("-", r#"strconv.Atoi: parsing "-": invalid syntax"#),
            ("9223372036854775808", r#"strconv.Atoi: parsing "9223372036854775808": value out of range"#),
            ("99999999999999999999", r#"strconv.Atoi: parsing "99999999999999999999": value out of range"#),
        ] {
            assert_eq!(go_atoi(s), Err(e.to_string()), "{s:?}");
        }
    }

    #[test]
    fn parse_float_like_go() {
        for (s, f) in [
            ("1_000", 1000.0),
            ("1e-400", 0.0),
            ("0x1p4", 16.0),
            ("017", 17.0),
            ("+.5", 0.5),
            ("Inf", f64::INFINITY),
            ("-infinity", f64::NEG_INFINITY),
            ("1.", 1.0),
            ("0x_1p0", 1.0),
            ("0x1.8p1", 3.0),
            ("0_1", 1.0),
            ("1e1_0", 1e10),
        ] {
            assert_eq!(go_parse_float(s), Ok(f), "{s:?}");
        }
        assert!(go_parse_float("nan").unwrap().is_nan());
        for s in ["0x1F", "0o17", "1__0", "_1", "1_", "1_.5", "1._5", "+nan", ".", "1e", ".inf", "0x"] {
            assert_eq!(go_parse_float(s), Err(format!("strconv.ParseFloat: parsing {}: invalid syntax", go_quote(s))));
        }
        for s in ["1e400", "-1e400", "0x1p99999"] {
            assert_eq!(
                go_parse_float(s),
                Err(format!("strconv.ParseFloat: parsing {}: value out of range", go_quote(s)))
            );
        }
    }

    #[test]
    fn format_float_like_go() {
        for (f, s) in [
            (0.0, "0"),
            (-0.0, "-0"),
            (-1.0, "-1"),
            (-1.5, "-1.5"),
            (-1000000.0, "-1e+06"),
            (-100000.0, "-100000"),
            (-0.0001, "-0.0001"),
            (-0.00001, "-1e-05"),
            (-123456789.0, "-1.23456789e+08"),
            (-1e21, "-1e+21"),
            (-1.25e-7, "-1.25e-07"),
            (-0.5, "-0.5"),
            (-1e100, "-1e+100"),
            (-123456.7, "-123456.7"),
        ] {
            assert_eq!(go_format_float(f), s, "{f}");
        }
    }

    #[test]
    fn string_slice() {
        assert_eq!(go_string_slice(&["a", "b", "c"]), "[a b c]");
        assert_eq!(go_string_slice(&[] as &[&str]), "[]");
    }

    #[test]
    fn quote_rune_like_go() {
        assert_eq!(go_quote_rune('a'), "'a'");
        assert_eq!(go_quote_rune('\''), r"'\''");
        assert_eq!(go_quote_rune('"'), r#"'"'"#);
        assert_eq!(go_quote_rune('\\'), r"'\\'");
        assert_eq!(go_quote_rune('\n'), r"'\n'");
        assert_eq!(go_quote_rune('\0'), r"'\x00'");
        assert_eq!(go_quote_rune('\u{feff}'), "'\\ufeff'");
    }

    #[test]
    fn quoted_lists() {
        assert_eq!(quotes::<&str>(&[]), "");
        assert_eq!(quotes(&["b", "a"]), r#""b", "a""#);
        assert_eq!(sorted_quotes(&["b", "a", "B"]), r#""B", "a", "b""#);
    }

    #[test]
    fn equal_fold_like_go() {
        assert!(go_equal_fold("GITHUB_TOKEN", "github_token"));
        assert!(go_equal_fold("\u{212a}", "k"));
        assert!(go_equal_fold("\u{17f}", "S"));
        assert!(!go_equal_fold("a", "ab"));
        assert!(!go_equal_fold("a", "b"));
    }

    /// Hexadecimal floats round once, like atofHex. The expected bits are the ones of strconv.ParseFloat in Go 1.27.
    #[test]
    fn parse_hex_float_rounds_like_go() {
        for (s, bits, out_of_range) in [
            ("0x10p-1075", 0x0000000000000008u64, false),
            ("0x1p-1074", 0x0000000000000001u64, false),
            ("0x1p-1075", 0x0000000000000000u64, false),
            ("0x3p-1076", 0x0000000000000001u64, false),
            ("0x1p-1076", 0x0000000000000000u64, false),
            ("0x1.8p-1075", 0x0000000000000001u64, false),
            ("0x1.00000000000008p0", 0x3ff0000000000000u64, false),
            ("0x1.00000000000008000001p0", 0x3ff0000000000001u64, false),
            ("0x1.00000000000018p0", 0x3ff0000000000002u64, false),
            ("0x1.fffffffffffff8p0", 0x4000000000000000u64, false),
            ("0x1.fffffffffffffp1023", 0x7fefffffffffffffu64, false),
            ("0x1.fffffffffffff8p1023", 0x7ff0000000000000u64, true),
            ("0x1p1024", 0x7ff0000000000000u64, true),
            ("0x1p-2000", 0x0000000000000000u64, false),
            ("0xffffffffffffffffffffp0", 0x44f0000000000000u64, false),
            ("0xffffffffffffffffffffp-1200", 0x0000000000000000u64, false),
            ("0x.8p1", 0x3ff0000000000000u64, false),
            ("0x1_0p0", 0x4030000000000000u64, false),
            ("-0x1.8p3", 0xc028000000000000u64, false),
            ("0x0p0", 0x0000000000000000u64, false),
            ("0x123456789abcdef0123456789p-100", 0x3fb23456789abcdfu64, false),
            ("0x1p+1023", 0x7fe0000000000000u64, false),
            ("0xfffffffffffffp-1074", 0x000fffffffffffffu64, false),
            ("0xfffffffffffff8p-1078", 0x0010000000000000u64, false),
        ] {
            let got = go_parse_float(s);
            if out_of_range {
                assert_eq!(got, Err(format!("strconv.ParseFloat: parsing {}: value out of range", go_quote(s))), "{s}");
            } else {
                assert_eq!(got.map(f64::to_bits), Ok(bits), "{s}");
            }
        }
    }

    /// `strings.EqualFold` in Go 1.27: simple case folding, so dotless `ı` is not `I` while Kelvin `K` is `k`.
    #[test]
    fn equal_fold_uses_simple_folding_like_go() {
        for (a, b, want) in [
            ("VAR_ı", "VAR_I", false),
            ("ı", "i", false),
            ("İ", "i", false),
            ("K", "k", true),
            ("ſ", "S", true),
            ("ς", "Σ", true),
            ("ǅ", "ǆ", true),
            ("ß", "ẞ", true),
            ("µ", "Μ", true),
            ("Straße", "STRASSE", false),
        ] {
            assert_eq!(go_equal_fold(a, b), want, "{a} {b}");
        }
    }

    /// `strconv.Atoi` reports an overflow where it happens, before a later character that is not a digit.
    #[test]
    fn atoi_reports_overflow_before_syntax_like_go() {
        let q = |s: &str, what: &str| Err(format!("strconv.Atoi: parsing {}: {what}", go_quote(s)));
        assert_eq!(go_atoi("18446744073709551616x"), q("18446744073709551616x", "value out of range"));
        assert_eq!(go_atoi("18446744073709551615x"), q("18446744073709551615x", "invalid syntax"));
        assert_eq!(go_atoi("123456789012345678x"), q("123456789012345678x", "invalid syntax"));
        assert_eq!(go_atoi("-9223372036854775809"), q("-9223372036854775809", "value out of range"));
        assert_eq!(go_atoi("-9223372036854775808"), Ok(i64::MIN));
        assert_eq!(go_atoi("00000000000000000000000001"), Ok(1));
    }

    /// Of two shortest decimals equally close to the value, Go takes the one with the even last digit.
    #[test]
    fn format_float_breaks_ties_like_go() {
        assert_eq!(go_format_float(-(1e15 + 0.25)), "-1.0000000000000002e+15");
        assert_eq!(go_format_float(1e15 + 0.25), "1.0000000000000002e+15");
        assert_eq!(go_format_float(9_007_199_254_740_992.0), "9.007199254740992e+15");
    }
}
