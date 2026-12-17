//! The port of command_injection_javascript.go: untrusted input that the script of actions/github-script hands to a
//! shell. There is no JavaScript parser, so the scan is small and conservative: it reads the structure that matters
//! (strings, comments, template literals and the parentheses of calls) and reports only the calls it can follow.
//!
//!   - The sources are `process.env.NAME` (when the step, its job or the workflow set NAME to an untrusted
//!     expression, the same judgement as for a shell variable), `context.payload.*` (the event, which the table of
//!     untrusted inputs knows as github.event.*), and the constants of the script that were set from them.
//!   - The sinks are the calls of child_process that run a shell (`exec`, `execSync`, and `spawn`, `execFile` and
//!     their sync forms with `shell: true`), a shell started with `-c` (`spawn('bash', ['-c', cmd])`), and
//!     `exec.exec(cmd)` of @actions/exec when the untrusted value is the program that runs.
//!   - A value is not reported when it is wrapped by a function (`Number(x)`, `shellEscape(x)`), is followed by a
//!     method that may clean it (`x.replace(...)`), or the script tests it with an anchored regular expression.
//!
//! An expression of the workflow written into the script (`${{ github.event.issue.title }}`) is blanked first: it is
//! a finding of template-injection.

use std::collections::{HashMap, HashSet};
use std::rc::Rc;

use crate::rules::taint::run_exprs::{expr_close, expr_reads_untrusted_input};
use crate::rules::taint::sanitize::{DEST_SHELL, safe_char, validating_regex};
use crate::rules::taint::{Data, GoRe, go_regex, trim_space};

// Classes of the bytes of a script.
const JS_CODE: u8 = 0;
/// A string, the text of a template literal, a comment or a regular expression.
const JS_TEXT: u8 = 1;
/// The `${` of a template literal.
const JS_TPL_OPEN: u8 = 2;
/// The `}` that ends a `${`.
const JS_TPL_CLOSE: u8 = 3;

fn is_space(c: u8) -> bool {
    matches!(c, b' ' | b'\t' | b'\n' | b'\r')
}

/// `strings.TrimLeft(s, " \t\r\n")`.
fn trim_left_ws(s: &[u8]) -> &[u8] {
    let i = s.iter().position(|&c| !is_space(c)).unwrap_or(s.len());
    &s[i..]
}

fn is_js_ident(c: u8) -> bool {
    c == b'_' || c == b'$' || c.is_ascii_alphanumeric()
}

/// `jsClassify`: the class of every byte of the script.
fn js_classify(src: &str) -> Vec<u8> {
    let s = src.as_bytes();
    let n = s.len();
    let mut cls = vec![JS_CODE; n];
    #[derive(Default)]
    struct Mode {
        tmpl: bool,
        braces: usize,
    }
    let mut stack = vec![Mode::default()];
    // the last byte before i that is not a space, and its offset
    let prev_sig = |i: usize| -> (u8, Option<usize>) {
        (0..i).rev().find(|&j| !is_space(s[j])).map_or((0, None), |j| (s[j], Some(j)))
    };
    let mut i = 0;
    while i < n {
        let c = s[i];
        let depth = stack.len();
        let m = stack.last_mut().unwrap();
        if m.tmpl {
            cls[i] = JS_TEXT;
            if c == b'\\' {
                if i + 1 < n {
                    cls[i + 1] = JS_TEXT;
                }
                i += 2;
            } else if c == b'`' {
                stack.pop();
                i += 1;
            } else if c == b'$' && i + 1 < n && s[i + 1] == b'{' {
                cls[i] = JS_TPL_OPEN;
                cls[i + 1] = JS_TPL_OPEN;
                stack.push(Mode::default());
                i += 2;
            } else {
                i += 1;
            }
            continue;
        }
        match c {
            b'\'' | b'"' => {
                let mut j = i + 1;
                while j < n && s[j] != c && s[j] != b'\n' {
                    if s[j] == b'\\' {
                        j += 1;
                    }
                    j += 1;
                }
                for k in cls.iter_mut().take((j + 1).min(n)).skip(i) {
                    *k = JS_TEXT;
                }
                i = j + 1;
            }
            b'`' => {
                cls[i] = JS_TEXT;
                stack.push(Mode { tmpl: true, braces: 0 });
                i += 1;
            }
            b'{' => {
                m.braces += 1;
                i += 1;
            }
            b'}' => {
                if m.braces == 0 && depth > 1 {
                    cls[i] = JS_TPL_CLOSE;
                    stack.pop();
                } else if m.braces > 0 {
                    m.braces -= 1;
                }
                i += 1;
            }
            b'/' => {
                if i + 1 < n && s[i + 1] == b'/' {
                    let j = src[i..].find('\n').unwrap_or(n - i);
                    for k in &mut cls[i..i + j] {
                        *k = JS_TEXT;
                    }
                    i += j;
                } else if i + 1 < n && s[i + 1] == b'*' {
                    let end = src[i + 2..].find("*/").map_or(n, |j| i + 2 + j + 2);
                    for k in &mut cls[i..end] {
                        *k = JS_TEXT;
                    }
                    i = end;
                } else {
                    let (p, at) = prev_sig(i);
                    if js_regex_allowed(s, p, at) {
                        let end = js_regex_end(s, i);
                        if end > i {
                            for k in &mut cls[i..end] {
                                *k = JS_TEXT;
                            }
                            i = end;
                            continue;
                        }
                    }
                    i += 1;
                }
            }
            _ => i += 1,
        }
    }
    cls
}

/// `jsRegexAllowed`: a `/` after the byte p (at offset at) starts a regular expression literal.
fn js_regex_allowed(s: &[u8], p: u8, at: Option<usize>) -> bool {
    let Some(at) = at else { return true };
    if b"(,=:[!&|?{};+-*%<>~^".contains(&p) {
        return true;
    }
    if is_js_ident(p) {
        let mut j = at as isize;
        while j >= 0 && is_js_ident(s[j as usize]) {
            j -= 1;
        }
        let word = &s[(j + 1) as usize..at + 1];
        return matches!(
            word,
            b"return"
                | b"typeof"
                | b"case"
                | b"in"
                | b"of"
                | b"delete"
                | b"void"
                | b"throw"
                | b"new"
                | b"else"
                | b"do"
                | b"yield"
                | b"await"
        );
    }
    false
}

/// `jsRegexEnd`: the offset after the regular expression literal that starts at i, or i when it is not one.
fn js_regex_end(s: &[u8], i: usize) -> usize {
    let mut in_class = false;
    let mut j = i + 1;
    while j < s.len() {
        match s[j] {
            b'\n' => return i,
            b'\\' => j += 1,
            b'[' => in_class = true,
            b']' => in_class = false,
            b'/' if !in_class => return j + 1,
            _ => {}
        }
        j += 1;
    }
    i
}

/// `jsSource`: a place the untrusted input comes from.
#[derive(Debug)]
struct JsSource {
    /// The variable ("env:BODY") or the property of the payload ("payload:issue.title").
    key: String,
    d: Data,
}

/// `jsRef`: a read of a source in the script.
#[derive(Debug, Clone)]
struct JsRef {
    start: usize,
    end: usize,
    src: Rc<JsSource>,
}

static RE_JS_ENV_DOT: GoRe =
    GoRe::new(|| go_regex(r"\bprocess\s*(?:\?\.|\.)\s*env\s*(?:\?\.|\.)\s*([A-Za-z_][A-Za-z0-9_]*)"));
static RE_JS_ENV_BRACKET: GoRe =
    GoRe::new(|| go_regex(r#"\bprocess\s*(?:\?\.|\.)\s*env\s*(?:\?\.\s*)?\[\s*['"]([A-Za-z_][A-Za-z0-9_]*)['"]\s*\]"#));
static RE_JS_PAYLOAD: GoRe =
    GoRe::new(|| go_regex(r"\b(?:github\.)?context\.payload((?:\s*\??\.\s*[A-Za-z_$][A-Za-z0-9_$]*)+)"));
static RE_JS_IDENT: GoRe = GoRe::new(|| go_regex(r"[A-Za-z_$][A-Za-z0-9_$]*"));
static RE_JS_DECL_SIMPLE: GoRe = GoRe::new(|| go_regex(r"\b(?:const|let|var)\s+([A-Za-z_$][A-Za-z0-9_$]*)\s*="));
static RE_JS_DECL_DESTR: GoRe = GoRe::new(|| go_regex(r"\b(?:const|let|var)\s*\{([^}]*)\}\s*="));

/// `jsScan`: what is known about one script while it is scanned.
struct JsScan<'e> {
    clean: String,
    cls: Vec<u8>,
    /// Judges a variable of the environment of the step.
    env: &'e mut dyn FnMut(&str) -> Option<Data>,
    /// A constant of the script and the source it holds.
    aliases: HashMap<String, Rc<JsSource>>,
    sources: HashMap<String, Option<Rc<JsSource>>>,
    /// The keys of the sources the script tests with an anchored regular expression, with the parts of the script
    /// that run only when such a test passes.
    validated: HashMap<String, Vec<(usize, usize)>>,
}

/// `jsHit`: a place where untrusted input reaches a shell.
#[derive(Debug, Clone)]
pub struct JsHit {
    pub start: usize,
    pub end: usize,
    /// "shell" (a call that runs a shell), "command" (the untrusted value is the program) or "shellc" (a shell
    /// started with -c).
    pub kind: &'static str,
    /// The callee.
    pub call: String,
    pub d: Data,
}

/// `scanJSCommandSinks`: the calls of the script that run untrusted input in a shell. env judges the variables of
/// the environment of the step.
pub fn scan_js_command_sinks(src: &str, env: &mut dyn FnMut(&str) -> Option<Data>) -> Vec<JsHit> {
    let clean = blank_exprs(src);
    let cls = js_classify(&clean);
    let mut sc =
        JsScan { clean, cls, env, aliases: HashMap::new(), sources: HashMap::new(), validated: HashMap::new() };
    sc.collect_aliases();
    sc.collect_validated();
    sc.find_sinks()
}

/// `blankExprs`: replaces every `${{ }}` expression by underscores of the same length.
fn blank_exprs(src: &str) -> String {
    if !src.contains("${{") {
        return src.to_string();
    }
    let mut b = src.as_bytes().to_vec();
    let mut i = 0;
    while i < src.len() {
        let Some(j) = src[i..].find("${{") else { break };
        let start = i + j;
        let Some(end) = expr_close(src, start + 3) else { break };
        let end = end + 2;
        for k in &mut b[start..end] {
            if *k != b'\n' {
                *k = b'_';
            }
        }
        i = end;
    }
    // the whole of every expression is replaced, so the text stays UTF-8
    String::from_utf8(b).unwrap_or_else(|e| String::from_utf8_lossy(e.as_bytes()).into_owned())
}

/// The replacement of `strings.NewReplacer("?.", ".", " ", "", "\t", "", "\n", "")`.
fn normalize_path(p: &str) -> String {
    let mut out = String::with_capacity(p.len());
    let mut rest = p;
    while let Some(c) = rest.chars().next() {
        if rest.starts_with("?.") {
            out.push('.');
            rest = &rest[2..];
            continue;
        }
        if !matches!(c, ' ' | '\t' | '\n') {
            out.push(c);
        }
        rest = &rest[c.len_utf8()..];
    }
    out
}

impl JsScan<'_> {
    fn b(&self, i: usize) -> u8 {
        self.clean.as_bytes()[i]
    }

    fn code(&self, i: isize) -> bool {
        i >= 0 && (i as usize) < self.cls.len() && self.cls[i as usize] == JS_CODE
    }

    fn is_code(&self, i: usize) -> bool {
        i < self.cls.len() && self.cls[i] == JS_CODE
    }

    /// `seg`: the text between two offsets, empty when they are not on characters.
    fn seg(&self, from: usize, to: usize) -> &str {
        self.clean.get(from..to).unwrap_or_default()
    }

    /// `source`: the source with the key, judged once.
    fn source(&mut self, key: String, judge: impl FnOnce(&mut Self) -> Option<Data>) -> Option<Rc<JsSource>> {
        if let Some(s) = self.sources.get(&key) {
            return s.clone();
        }
        let s = judge(self).map(|d| Rc::new(JsSource { key: key.clone(), d }));
        self.sources.insert(key, s.clone());
        s
    }

    fn env_source(&mut self, name: &str) -> Option<Rc<JsSource>> {
        self.source(format!("env:{name}"), |sc| (sc.env)(name).filter(Data::is_untrusted))
    }

    fn payload_source(&mut self, path: &str) -> Option<Rc<JsSource>> {
        self.source(format!("payload:{path}"), |_| {
            let e = format!("github.event.{path}");
            expr_reads_untrusted_input(&e).then(|| Data::untrusted(e))
        })
    }

    /// `directRefs`: the reads of a source (not of a constant) in the code between two offsets.
    fn direct_refs(&mut self, from: usize, to: usize) -> Vec<JsRef> {
        let mut refs = Vec::new();
        let seg = self.seg(from, to).to_string();
        let mut add = |sc: &Self, start: usize, end: usize, src: Option<Rc<JsSource>>| {
            if let Some(src) = src
                && sc.is_code(start)
            {
                refs.push(JsRef { start, end, src });
            }
        };
        for m in RE_JS_ENV_DOT.captures_iter(&seg) {
            let (m0, g) = (m.get(0).unwrap(), m.get(1).unwrap());
            let src = self.env_source(g.as_str());
            add(self, from + m0.start(), from + m0.end(), src);
        }
        for m in RE_JS_ENV_BRACKET.captures_iter(&seg) {
            let (m0, g) = (m.get(0).unwrap(), m.get(1).unwrap());
            let src = self.env_source(g.as_str());
            add(self, from + m0.start(), from + m0.end(), src);
        }
        for m in RE_JS_PAYLOAD.captures_iter(&seg) {
            let (m0, g) = (m.get(0).unwrap(), m.get(1).unwrap());
            let path = normalize_path(g.as_str());
            let path = path.strip_prefix('.').unwrap_or(&path);
            let src = self.payload_source(path);
            add(self, from + m0.start(), from + m0.end(), src);
        }
        refs
    }

    /// `identRefs`: the reads of the constants that hold a source in the code between two offsets.
    fn ident_refs(&self, from: usize, to: usize) -> Vec<JsRef> {
        if self.aliases.is_empty() {
            return Vec::new();
        }
        let mut refs = Vec::new();
        let seg = self.seg(from, to);
        for m in RE_JS_IDENT.find_iter(seg) {
            let start = from + m.start();
            let Some(src) = self.aliases.get(m.as_str()) else { continue };
            if !self.is_code(start) {
                continue;
            }
            if self.prev_byte(start) == b'.' {
                continue; // a property of something else
            }
            refs.push(JsRef { start, end: from + m.end(), src: src.clone() });
        }
        refs
    }

    fn prev_byte(&self, i: usize) -> u8 {
        self.clean.as_bytes()[..i].iter().rev().copied().find(|&c| !is_space(c)).unwrap_or(0)
    }

    fn refs(&mut self, from: usize, to: usize) -> Vec<JsRef> {
        let mut refs = self.direct_refs(from, to);
        refs.extend(self.ident_refs(from, to));
        refs.sort_by_key(|r| r.start);
        refs
    }

    /// `collectAliases`: the constants that hold a source. It runs more than once so that a constant built from
    /// another one is found whatever the order.
    fn collect_aliases(&mut self) {
        for _ in 0..3 {
            let before = self.aliases.len();
            let decls: Vec<(usize, usize, String)> = RE_JS_DECL_SIMPLE
                .captures_iter(&self.clean)
                .map(|m| (m.get(0).unwrap().start(), m.get(0).unwrap().end(), m[1].to_string()))
                .collect();
            for (start, end0, name) in decls {
                if !self.is_code(start) || self.aliases.contains_key(&name) {
                    continue;
                }
                let end = self.statement_end(end0);
                for r in self.refs(end0, end) {
                    if !self.sanitized(&r, end0, end) {
                        self.aliases.insert(name, r.src);
                        break;
                    }
                }
            }
            let destrs: Vec<(usize, usize, String)> = RE_JS_DECL_DESTR
                .captures_iter(&self.clean)
                .map(|m| (m.get(0).unwrap().start(), m.get(0).unwrap().end(), m[1].to_string()))
                .collect();
            for (start, end0, names) in destrs {
                if !self.is_code(start) {
                    continue;
                }
                let end = self.statement_end(end0);
                let rhs = trim_space(self.seg(end0, end)).to_string();
                for part in names.split(',') {
                    let (mut prop, mut local) = (part, part);
                    if let Some(i) = part.find(':') {
                        (prop, local) = (&part[..i], &part[i + 1..]);
                    }
                    if let Some(i) = local.find('=') {
                        local = &local[..i];
                    }
                    if let Some(i) = prop.find('=') {
                        prop = &prop[..i];
                    }
                    let (prop, local) = (trim_space(prop), trim_space(local));
                    if !RE_JS_IDENT.is_match(local) || prop.is_empty() {
                        continue;
                    }
                    if let Some(src) = self.destructured_source(&rhs, prop) {
                        self.aliases.insert(local.to_string(), src);
                    }
                }
            }
            if self.aliases.len() == before {
                break;
            }
        }
    }

    /// `destructuredSource`: the source that the property `prop` of the right side of a destructuring comes from.
    /// The right side is normalized first (`await` and optional chaining `?.` are dropped, outer parentheses are
    /// peeled), then split at the `||` and `??` outside of brackets and strings; the first alternative that is a
    /// source decides.
    fn destructured_source(&mut self, rhs: &str, prop: &str) -> Option<Rc<JsSource>> {
        let stripped = strip_js_comments(rhs);
        let t = trim_space(&stripped);
        let mut rhs = trim_space(t.strip_suffix(';').unwrap_or(t)).replace("?.", ".");
        rhs = trim_space(rhs.strip_prefix("await ").unwrap_or(&rhs)).to_string();
        while rhs.len() > 1 && rhs.starts_with('(') && js_wrapped(&rhs) {
            let inner = trim_space(&rhs[1..rhs.len() - 1]);
            rhs = trim_space(inner.strip_prefix("await ").unwrap_or(inner)).to_string();
        }
        let alts = split_js_alternatives(&rhs);
        if alts.len() > 1 {
            for alt in alts {
                if let Some(src) = self.destructured_source(&alt, prop) {
                    return Some(src);
                }
            }
            return None;
        }
        let rhs = rhs.trim_start_matches(['.', ' ']);
        if rhs == "process.env" {
            return self.env_source(prop);
        }
        if rhs.starts_with("context.payload") || rhs.starts_with("github.context.payload") {
            let p = rhs.strip_prefix("github.").unwrap_or(rhs);
            let p = p.strip_prefix("context.payload").unwrap_or(p);
            let p = p.strip_prefix('.').unwrap_or(p);
            let mut path: String = p.chars().filter(|c| !matches!(c, ' ' | '\t' | '\n')).collect();
            if !path.is_empty() {
                path.push('.');
            }
            return self.payload_source(&format!("{path}{prop}"));
        }
        None
    }

    /// `statementEnd`: the end of the statement that starts at i: the first `;` outside of brackets, or the first
    /// line break outside of brackets where the statement cannot go on.
    fn statement_end(&self, i: usize) -> usize {
        let mut depth = 0i32;
        for j in i..self.clean.len() {
            if !self.is_code(j) {
                continue;
            }
            match self.b(j) {
                b'(' | b'[' | b'{' => depth += 1,
                b')' | b']' | b'}' => {
                    depth -= 1;
                    if depth < 0 {
                        return j;
                    }
                }
                b';' if depth == 0 => return j,
                b'\n' if depth == 0 && !self.continues(j) => return j,
                _ => {}
            }
        }
        self.clean.len()
    }

    /// `continues`: the statement goes on after the line break at i: the line ends with an operator or the next
    /// line starts with one.
    fn continues(&self, i: usize) -> bool {
        let prev = self.prev_byte(i);
        if prev != 0 && b"+-*/%=&|?:,.<>(".contains(&prev) {
            return true;
        }
        for &c in &self.clean.as_bytes()[i + 1..] {
            if is_space(c) {
                continue;
            }
            return b"+-*/%&|?:.<>".contains(&c);
        }
        false
    }

    /// `sanitized`: the read is wrapped in something that may make the value harmless: a call of a function (other
    /// than String), a method that is not a plain string method, a property. from and to bound the expression.
    fn sanitized(&self, r: &JsRef, from: usize, to: usize) -> bool {
        let s = self.clean.as_bytes();
        // what follows: `.method(...)` or `.property`
        let mut j = r.end;
        while j < to {
            while j < to && matches!(s[j], b' ' | b'\t' | b'\n') {
                j += 1;
            }
            if j + 1 < to && s[j] == b'?' && s[j + 1] == b'.' {
                j += 1;
            }
            if j >= to || s[j] != b'.' {
                break;
            }
            j += 1;
            let mut k = j;
            while k < to && is_js_ident(s[k]) {
                k += 1;
            }
            let name = &self.clean[j..k];
            if !(k < to && s[k] == b'(') || !JS_PASS_METHODS.contains(&name) {
                return true;
            }
            let close = self.match_paren(k);
            if close < 0 || (close as usize) < k {
                return true;
            }
            j = close as usize + 1;
        }
        // what encloses it: a call of a function other than String
        let mut depth = 0;
        let mut j = r.start as isize - 1;
        while j >= from as isize {
            let ju = j as usize;
            if self.cls[ju] == JS_TPL_OPEN {
                break;
            }
            if self.code(j) {
                match s[ju] {
                    b')' => depth += 1,
                    b'(' => {
                        if depth > 0 {
                            depth -= 1;
                        } else {
                            let mut k = ju;
                            while k > from && (is_js_ident(s[k - 1]) || s[k - 1] == b'.') {
                                k -= 1;
                            }
                            let callee = &self.clean[k..ju];
                            if !callee.is_empty() && callee != "String" {
                                return true;
                            }
                        }
                    }
                    _ => {}
                }
            }
            j -= 1;
        }
        false
    }

    /// `matchParen`: the offset of the `)` that closes the `(` at i, or -1.
    fn match_paren(&self, i: usize) -> isize {
        let mut depth = 0;
        for j in i..self.clean.len() {
            if !self.is_code(j) {
                continue;
            }
            match self.b(j) {
                b'(' => depth += 1,
                b')' => {
                    depth -= 1;
                    if depth == 0 {
                        return j as isize;
                    }
                }
                _ => {}
            }
        }
        -1
    }

    /// `collectValidated`: the sources that the script tests with an anchored regular expression that allows only
    /// harmless characters (see [`js_validating_regex`]), with the parts of the script that run only when the test
    /// passes (see [`JsScan::guarded`]). The test may also be the value of a constant that such a place checks
    /// (`const ok = /^a$/.test(v); if (!ok) throw ...`). A test whose failure does not keep the script from going on
    /// (a statement of its own, a constant that nothing checks) makes nothing safe.
    fn collect_validated(&mut self) {
        for (test, re) in [(true, &RE_JS_TEST_ANCHORED), (false, &RE_JS_MATCH_ANCHORED)] {
            let groups: Vec<(usize, usize, usize, usize)> = re
                .captures_iter(&self.clean)
                .filter(|m| js_validating_regex(&m[if test { 1 } else { 2 }], &m[if test { 2 } else { 3 }]))
                .map(|m| {
                    let (m0, g) = (m.get(0).unwrap(), m.get(if test { 3 } else { 1 }).unwrap());
                    (m0.start(), m0.end(), g.start(), g.end())
                })
                .collect();
            for (start, end, a, b) in groups {
                // not in a comment or a string
                if !self.is_code(a) {
                    continue;
                }
                // the end of the call: the `)` of test(...), or the one that closes match(
                let end = if test {
                    end
                } else {
                    match self.clean[b..end].find('(').map(|i| self.match_paren(b + i)) {
                        Some(close) if close >= 0 => close as usize + 1,
                        _ => end,
                    }
                };
                let mut ranges: Vec<(usize, usize)> = self.guarded(start, end).into_iter().collect();
                if ranges.is_empty()
                    && let Some(name) = self.const_of(start, end)
                {
                    let s = self.clean.as_bytes();
                    for (i, _) in self.clean[end..].match_indices(name.as_str()) {
                        let (o, oe) = (end + i, end + i + name.len());
                        let whole = !(o > 0 && (is_js_ident(s[o - 1]) || s[o - 1] == b'.'))
                            && !(oe < s.len() && is_js_ident(s[oe]));
                        if whole && self.is_code(o) {
                            ranges.extend(self.guarded(o, oe));
                        }
                    }
                }
                if ranges.is_empty() {
                    continue;
                }
                for r in self.refs(a, b) {
                    self.validated.entry(r.src.key.clone()).or_default().extend(ranges.iter().copied());
                }
            }
        }
    }

    /// The offset of the last byte before i that is neither a space nor text (a string, a comment, a regular
    /// expression).
    fn prev_code(&self, i: usize) -> Option<usize> {
        (0..i.min(self.cls.len())).rev().find(|&j| self.cls[j] != JS_TEXT && !is_space(self.b(j)))
    }

    /// The offset of the first byte from i on that is neither a space nor text.
    fn next_code(&self, i: usize) -> Option<usize> {
        (i..self.cls.len()).find(|&j| self.cls[j] != JS_TEXT && !is_space(self.b(j)))
    }

    /// The code at i starts with the operator.
    fn op_at(&self, i: Option<usize>, op: &str) -> bool {
        i.is_some_and(|i| self.is_code(i) && self.clean.as_bytes()[i..].starts_with(op.as_bytes()))
    }

    /// The identifier that ends at i (exclusive), when it is not a property (`a.if`).
    fn word_before(&self, i: usize) -> &str {
        let s = self.clean.as_bytes();
        let mut k = i;
        while k > 0 && is_js_ident(s[k - 1]) {
            k -= 1;
        }
        if k > 0 && s[k - 1] == b'.' {
            return "";
        }
        &self.clean[k..i]
    }

    /// The offset of the `(` that the `)` at i closes.
    fn open_paren(&self, i: usize) -> Option<usize> {
        let mut depth = 0;
        for j in (0..=i).rev() {
            if !self.is_code(j) {
                continue;
            }
            match self.b(j) {
                b')' => depth += 1,
                b'(' => {
                    depth -= 1;
                    if depth == 0 {
                        return Some(j);
                    }
                }
                _ => {}
            }
        }
        None
    }

    /// The offset after the `}` that closes the `{` at i.
    fn block_end(&self, i: usize) -> Option<usize> {
        let mut depth = 0;
        for j in i..self.cls.len() {
            if !self.is_code(j) {
                continue;
            }
            match self.b(j) {
                b'{' => depth += 1,
                b'}' => {
                    depth -= 1;
                    if depth == 0 {
                        return Some(j + 1);
                    }
                }
                _ => {}
            }
        }
        None
    }

    /// A statement starts at i: after `;` or a block, or on a new line after a call (not after the condition of an
    /// `if` or a loop, whose statement it is).
    fn stmt_start(&self, i: usize) -> bool {
        let Some(p) = self.prev_code(i) else { return true };
        if !self.is_code(p) {
            return false;
        }
        match self.b(p) {
            b';' | b'{' | b'}' => true,
            b')' if self.clean.as_bytes()[p..i].contains(&b'\n') => self.open_paren(p).is_some_and(|o| {
                !matches!(self.word_before(self.prev_code(o).map_or(0, |q| q + 1)), "if" | "for" | "while" | "with")
            }),
            _ => false,
        }
    }

    /// The end of the statement or expression that starts at i: a `;`, a bracket it does not open, or a new line
    /// that starts a name after a complete expression.
    fn stmt_end(&self, i: usize) -> usize {
        let s = self.clean.as_bytes();
        let mut depth = 0;
        let mut last = 0u8;
        for j in i..s.len() {
            match self.cls[j] {
                JS_CODE => {}
                JS_TPL_OPEN => depth += 1,
                JS_TPL_CLOSE if depth == 0 => return j,
                JS_TPL_CLOSE => depth -= 1,
                _ => {}
            }
            if !self.is_code(j) {
                continue;
            }
            match s[j] {
                b'(' | b'[' | b'{' => depth += 1,
                b')' | b']' | b'}' => {
                    if depth == 0 {
                        return j;
                    }
                    depth -= 1;
                }
                b';' if depth == 0 => return j + 1,
                b'\n'
                    if depth == 0
                        && last != 0
                        && !b"&|+-*/%=,(?:!<>.".contains(&last)
                        && self.next_code(j).is_some_and(|k| is_js_ident(s[k]) && !s[k].is_ascii_digit()) =>
                {
                    return j;
                }
                _ => {}
            }
            if !is_space(s[j]) {
                last = s[j];
            }
        }
        s.len()
    }

    /// The statement from i to end leaves the script or the function: `throw`, `return` or `process.exit(...)`, or a
    /// block with such a statement at its top.
    fn exits(&self, i: usize, end: usize) -> bool {
        let s = self.clean.as_bytes();
        let leaves = |j: usize| {
            let w = &s[j..];
            let word = |kw: &[u8]| w.starts_with(kw) && !w.get(kw.len()).is_some_and(|&c| is_js_ident(c));
            word(b"throw") || word(b"return") || w.starts_with(b"process.exit(")
        };
        if s[i] != b'{' {
            return leaves(i);
        }
        let mut depth = 0;
        for j in i + 1..end.saturating_sub(1) {
            if !self.is_code(j) {
                continue;
            }
            match s[j] {
                b'(' | b'[' | b'{' => depth += 1,
                b')' | b']' | b'}' => depth -= 1,
                _ if depth == 0 && !is_js_ident(s[j - 1]) && leaves(j) && self.stmt_start(j) => return true,
                _ => {}
            }
        }
        false
    }

    /// The statement at i may be skipped: it is the statement of an `if`, an `else` or a loop, or it follows a
    /// label (`case 'a':`, which a `switch` may jump past).
    fn nested(&self, i: usize) -> bool {
        let Some(p) = self.prev_code(i) else { return false };
        if !self.is_code(p) {
            return true;
        }
        match self.b(p) {
            b')' => self.open_paren(p).is_none_or(|o| {
                matches!(self.word_before(self.prev_code(o).map_or(0, |q| q + 1)), "if" | "for" | "while" | "with")
            }),
            b':' => true,
            _ => matches!(self.word_before(p + 1), "else" | "do"),
        }
    }

    /// The end of the block that holds the statement at i: the offset after its `}`, or the end of the script at the
    /// top level. None when that is not known: the block does not close, or the statement is in a `${}` of a template
    /// literal.
    fn enclosing_end(&self, i: usize) -> Option<usize> {
        let (mut depth, mut tpl) = (0, 0);
        for j in (0..i.min(self.cls.len())).rev() {
            match (self.cls[j], self.b(j)) {
                (JS_TPL_CLOSE, _) => tpl += 1,
                (JS_TPL_OPEN, b'{') if tpl == 0 => return None,
                (JS_TPL_OPEN, b'{') => tpl -= 1,
                (JS_CODE, b'}') => depth += 1,
                // the cases of a switch are not run one after the other
                (JS_CODE, b'{') if depth == 0 => {
                    let switch = self.prev_code(j).filter(|&p| self.b(p) == b')').and_then(|p| self.open_paren(p));
                    if switch.is_some_and(|o| self.word_before(self.prev_code(o).map_or(0, |q| q + 1)) == "switch") {
                        return None;
                    }
                    return self.block_end(j);
                }
                (JS_CODE, b'{') => depth -= 1,
                _ => {}
            }
        }
        Some(self.clean.len())
    }

    /// The part of the script that runs only when the operand from s to e (a test, or a constant that holds its
    /// result) is true: the statement of an `if` whose condition joins it with `&&` (`if (t && u) {...}`), or the
    /// rest of the block after an `if` whose condition joins `!t` with `||` and whose statement leaves
    /// (`if (!t) throw ...`); the right of `t && ...` or `!t || ...` in a statement of its own, or the rest of the block
    /// after `t || process.exit(1)`. Only the rest of the block that holds the check: the check of a function that is
    /// not called, of an `if` or a loop that is skipped, does not run, `return` leaves only the function and a `try`
    /// catches the `throw`.
    fn guarded(&self, s: usize, e: usize) -> Option<(usize, usize)> {
        let b = self.clean.as_bytes();
        let mut from = s;
        let mut neg = false;
        if let Some(p) = self.prev_code(s)
            && self.is_code(p)
            && b[p] == b'!'
        {
            if self.prev_code(p).is_some_and(|q| b[q] == b'!') {
                return None;
            }
            (from, neg) = (p, true);
        }
        let after = self.next_code(e);
        // the `(` of the condition the operand is in, or the start of its statement
        let mut depth = 0;
        let mut j = from;
        let open = loop {
            if j == 0 {
                break None;
            }
            j -= 1;
            match self.cls[j] {
                JS_TEXT => continue,
                JS_CODE => {}
                JS_TPL_CLOSE => {
                    depth += 1;
                    continue;
                }
                _ if depth > 0 => {
                    depth -= 1;
                    continue;
                }
                _ => return None,
            }
            match b[j] {
                b')' | b']' => depth += 1,
                b'[' if depth > 0 => depth -= 1,
                b'(' if depth > 0 => depth -= 1,
                b'(' => break Some(j),
                b'[' => return None,
                b';' | b'{' | b'}' if depth == 0 => break None,
                _ => {}
            }
        };
        let Some(open) = open else {
            // a statement of its own
            if !self.stmt_start(from) {
                return None;
            }
            let rhs = after? + 2;
            if self.op_at(after, "&&") && !neg || self.op_at(after, "||") && neg {
                return Some((rhs, self.stmt_end(rhs)));
            }
            let k = self.next_code(rhs)?;
            if self.op_at(after, "||") && !neg && self.clean.as_bytes()[k..].starts_with(b"process.exit(") {
                return Some((self.stmt_end(k), self.enclosing_end(from)?));
            }
            return None;
        };
        // the condition of an if, of which the operand is one of the terms
        let kw_end = self.prev_code(open).map_or(0, |q| q + 1);
        if self.word_before(kw_end) != "if" {
            return None;
        }
        let close = self.match_paren(open);
        if close < 0 || (close as usize) < e {
            return None;
        }
        let close = close as usize;
        let joined = |i: Option<usize>| self.op_at(i, "&&") || self.op_at(i, "||");
        let left = self.prev_code(from);
        if !(left == Some(open) || left.is_some_and(|l| l > 0 && joined(Some(l - 1)))) {
            return None;
        }
        if !(after == Some(close) || joined(after)) {
            return None;
        }
        let (mut and, mut or) = (false, false);
        let mut depth = 0;
        for k in open + 1..close {
            if !self.is_code(k) {
                continue;
            }
            match b[k] {
                b'(' | b'[' | b'{' => depth += 1,
                b')' | b']' | b'}' => depth -= 1,
                b'?' if depth == 0 => return None,
                _ if depth == 0 && b[k..].starts_with(b"&&") => and = true,
                _ if depth == 0 && b[k..].starts_with(b"||") => or = true,
                _ => {}
            }
        }
        let body = self.next_code(close + 1)?;
        let body_end = if b[body] == b'{' { self.block_end(body)? } else { self.stmt_end(body) };
        if !neg && !or {
            return Some((body, body_end));
        }
        let kw = kw_end - 2;
        if neg && !and && self.exits(body, body_end) && !self.nested(kw) {
            return Some((body_end, self.enclosing_end(kw)?));
        }
        None
    }

    /// The name of the constant whose value is the expression from start to end (`const ok = /^a$/.test(v);`).
    fn const_of(&self, start: usize, end: usize) -> Option<String> {
        let b = self.clean.as_bytes();
        let eq = self.prev_code(start)?;
        if !self.is_code(eq) || b[eq] != b'=' || eq > 0 && b"=!<>+-*/%&|^?".contains(&b[eq - 1]) {
            return None;
        }
        let name_end = self.prev_code(eq)? + 1;
        let name = self.word_before(name_end);
        if name.is_empty() || name.as_bytes()[0].is_ascii_digit() {
            return None;
        }
        let kw_end = self.prev_code(name_end - name.len())? + 1;
        if self.word_before(kw_end) != "const" {
            return None;
        }
        // the expression is the whole value
        let mut j = end;
        let mut newline = false;
        while j < b.len() && is_space(b[j]) {
            newline |= b[j] == b'\n';
            j += 1;
        }
        let whole = j >= b.len() || b[j] == b';' || newline && is_js_ident(b[j]) && !b[j].is_ascii_digit();
        whole.then(|| name.to_string())
    }

    /// `cpImports`: what the script imported from child_process: the names of the namespace objects and the local
    /// names of the functions.
    fn cp_imports(&self) -> (HashSet<String>, HashMap<String, String>) {
        let mut spaces: HashSet<String> =
            ["child_process", "cp", "childProcess"].iter().map(|s| s.to_string()).collect();
        let mut funcs = HashMap::new();
        let add_names = |funcs: &mut HashMap<String, String>, list: &str| {
            for part in list.trim_matches(['{', '}', ' ', '\n', '\t']).split(',') {
                let (mut name, mut local) = (part, part);
                if let Some(i) = part.find(':') {
                    (name, local) = (&part[..i], &part[i + 1..]);
                } else if let Some(i) = part.find(" as ") {
                    (name, local) = (&part[..i], &part[i + 4..]);
                }
                let (name, local) = (trim_space(name), trim_space(local));
                if !name.is_empty() && !local.is_empty() {
                    funcs.insert(local.to_string(), name.to_string());
                }
            }
        };
        for m in RE_JS_REQUIRE.captures_iter(&self.clean) {
            let g = |i: usize| m.get(i).map_or("", |g| g.as_str());
            // g(1) is what the require is bound to, g(2) the member that is taken from it
            // (`require('child_process').execSync`)
            if !g(2).is_empty() && !g(1).is_empty() && !g(1).starts_with('{') {
                funcs.insert(g(1).to_string(), g(2).to_string());
                continue;
            }
            for x in [g(1), g(5)] {
                if x.starts_with('{') {
                    add_names(&mut funcs, x);
                }
            }
            for x in [g(1), g(3), g(4)] {
                if !x.is_empty() && !x.starts_with('{') {
                    spaces.insert(x.to_string());
                }
            }
        }
        for m in RE_JS_PROMISIFY.captures_iter(&self.clean) {
            funcs.insert(m[1].to_string(), m[2].to_string());
        }
        (spaces, funcs)
    }

    /// `findSinks`: the calls that run a shell with untrusted input.
    fn find_sinks(&mut self) -> Vec<JsHit> {
        let (spaces, funcs) = self.cp_imports();
        let calls: Vec<(usize, usize, Option<String>, String, usize)> = RE_JS_CALL
            .captures_iter(&self.clean)
            .map(|m| {
                let m0 = m.get(0).unwrap();
                let name = m.get(2).unwrap();
                (m0.start(), m0.end(), m.get(1).map(|r| r.as_str().to_string()), name.as_str().to_string(), name.end())
            })
            .collect();
        let mut hits = Vec::new();
        for (m0, m1, recv, name, _) in calls {
            if !self.is_code(m0) {
                continue;
            }
            let recv = recv.unwrap_or_default();
            let mut name = name;
            let mut open = m1 - 1;
            while self.b(open) != b'(' {
                open -= 1;
            }
            let mut api = ""; // "cp" or "actions"
            if !recv.is_empty() && spaces.contains(&recv) && JS_CP_CALLS.contains(&name.as_str()) {
                // `const exec = require('child_process'); exec.exec(cmd)` is child_process, which runs a shell
                api = "cp";
            } else if recv == "exec" && (name == "exec" || name == "getExecOutput") {
                api = "actions";
            } else if recv.is_empty()
                && self.prev_byte(m0) == b'.'
                && JS_CP_CALLS.contains(&name.as_str())
                && RE_JS_REQUIRE_CP.is_match(&self.clean[..m0])
            {
                api = "cp";
            } else if recv.is_empty()
                && self.prev_byte(m0) != b'.'
                && let Some(real) = funcs.get(&name)
                && JS_CP_CALLS.contains(&real.as_str())
            {
                name = real.clone();
                api = "cp";
            }
            if api.is_empty() {
                continue;
            }
            let close = self.match_paren(open);
            let close = if close < 0 { self.clean.len() } else { close as usize };
            let args = self.split_args(open + 1, close);
            if args.is_empty() {
                continue;
            }
            let callee: String = self.clean[m0..open].split_whitespace().collect();
            if let Some(h) = self.judge_call(api, &name, &callee, &args, m0) {
                hits.push(h);
            }
        }
        hits.sort_by_key(|h| h.start);
        hits
    }

    /// `splitArgs`: splits the arguments of a call at the commas outside of brackets and strings.
    fn split_args(&self, from: usize, to: usize) -> Vec<JsSpan> {
        let mut out = Vec::new();
        let (mut depth, mut start) = (0i32, from);
        let mut j = from;
        while j < to {
            if self.cls[j] == JS_TPL_OPEN {
                depth += 1;
                j += 2; // the `{` of `${`
                continue;
            }
            if self.cls[j] == JS_TPL_CLOSE {
                depth -= 1;
                j += 1;
                continue;
            }
            if self.is_code(j) {
                match self.b(j) {
                    b'(' | b'[' | b'{' => depth += 1,
                    b')' | b']' | b'}' => depth -= 1,
                    b',' if depth == 0 => {
                        out.push(JsSpan { from: start, to: j });
                        start = j + 1;
                    }
                    _ => {}
                }
            }
            j += 1;
        }
        if start <= to && !trim_space(self.seg(start, to)).is_empty() {
            out.push(JsSpan { from: start, to });
        }
        out
    }

    /// `untrustedIn`: the first read of an untrusted source in the span that nothing makes harmless.
    fn untrusted_in(&mut self, sp: JsSpan) -> Option<JsRef> {
        self.refs(sp.from, sp.to).into_iter().find(|r| {
            !self.validated.get(&r.src.key).is_some_and(|v| v.iter().any(|&(a, b)| a <= r.start && r.start < b))
                && !self.sanitized(r, sp.from, sp.to)
        })
    }

    /// `startsWithRef`: the span starts with the read: it is the read, or a string or template whose first element
    /// is the read, or a concatenation that starts with it.
    fn starts_with_ref(&self, sp: JsSpan, r: &JsRef) -> bool {
        let s = self.clean.as_bytes();
        let mut i = sp.from;
        while i < sp.to && b" \t\n\r`'\"(".contains(&s[i]) {
            i += 1;
        }
        if i < sp.to && self.cls[i] == JS_TPL_OPEN {
            i += 2;
            while i < sp.to && s[i] == b' ' {
                i += 1;
            }
        }
        i == r.start
    }

    /// `judgeCall`.
    fn judge_call(&mut self, api: &str, name: &str, callee: &str, args: &[JsSpan], start: usize) -> Option<JsHit> {
        let hit = |r: JsRef, kind: &'static str| {
            Some(JsHit { start, end: r.end, kind, call: callee.to_string(), d: r.src.d.clone() })
        };
        // a shell started with -c: the next element after '-c' holds the script
        if args.len() >= 2
            && let Some(r) = self.shell_c_script(args)
        {
            return hit(r, "shellc");
        }
        if api == "actions" {
            if let Some(r) = self.untrusted_in(args[0])
                && self.starts_with_ref(args[0], &r)
            {
                return hit(r, "command");
            }
            return None;
        }
        match name {
            "exec" | "execSync" => {
                if let Some(r) = self.untrusted_in(args[0]) {
                    return hit(r, "shell");
                }
            }
            "spawn" | "spawnSync" | "execFile" | "execFileSync" => {
                if !self.has_shell_option(args) {
                    return None;
                }
                let mut spans = vec![args[0]];
                if args.len() > 1 && trim_space(self.seg(args[1].from, args[1].to)).starts_with('[') {
                    spans.push(args[1]);
                }
                for sp in spans {
                    if let Some(r) = self.untrusted_in(sp) {
                        return hit(r, "shell");
                    }
                }
            }
            _ => {}
        }
        None
    }

    /// `hasShellOption`: an options argument of the call has a property `shell` of its own set to true or to a
    /// string (the path of a shell). The key may be quoted (`'shell': true`), which names the same property; v2
    /// read only the bare key. A property of a nested object, a comment, a string that is not a key and a template
    /// literal do not count: only the object at depth one is read.
    fn has_shell_option(&self, args: &[JsSpan]) -> bool {
        let s = self.clean.as_bytes();
        // the value after a key that ends before `at` makes it a shell option
        let shell_value = |at: usize, to: usize| -> bool {
            let rest = trim_left_ws(&s[at..to]);
            let Some(v) = rest.strip_prefix(b":") else { return false };
            let v = trim_left_ws(v);
            v.starts_with(b"true") || v.first().is_some_and(|c| b"'\"`".contains(c))
        };
        for a in args {
            if !trim_space(self.seg(a.from, a.to)).starts_with('{') {
                continue;
            }
            let mut depth = 0;
            for j in a.from..a.to {
                if !self.is_code(j) {
                    if depth == 1 && self.quoted_key(j, a.from, a.to, "shell") && shell_value(j + 7, a.to) {
                        return true;
                    }
                    continue;
                }
                match s[j] {
                    b'{' | b'[' | b'(' => depth += 1,
                    b'}' | b']' | b')' => depth -= 1,
                    _ => {
                        if depth != 1 || !s[j..a.to].starts_with(b"shell") || (j > a.from && is_js_ident(s[j - 1])) {
                            continue;
                        }
                        if shell_value(j + 5, a.to) {
                            return true;
                        }
                    }
                }
            }
        }
        false
    }

    /// `quotedKey`: a string that starts at i, between from and to, is exactly the name in quotes and stands where
    /// an object has a key: after the `{` or a `,` of the object.
    fn quoted_key(&self, i: usize, from: usize, to: usize, name: &str) -> bool {
        let s = self.clean.as_bytes();
        let q = s[i];
        let end = i + name.len() + 1; // the closing quote
        if !matches!(q, b'\'' | b'"') || end >= to || s[end] != q || &s[i + 1..end] != name.as_bytes() {
            return false;
        }
        // the quote opens the string (it does not sit in a comment or another string) and the string ends there
        if (i > from && !self.is_code(i - 1)) || self.is_code(end) || (end + 1 < to && !self.is_code(end + 1)) {
            return false;
        }
        let before = (from..i).rev().find(|&k| !is_space(s[k]));
        before.is_some_and(|k| self.is_code(k) && matches!(s[k], b'{' | b','))
    }

    /// `matchClose`: the offset of the bracket that closes the one at i.
    fn match_close(&self, i: usize) -> Option<usize> {
        let mut depth = 0;
        let mut j = i;
        while j < self.clean.len() {
            if self.cls[j] == JS_TPL_OPEN {
                depth += 1;
                j += 2;
                continue;
            }
            if self.cls[j] == JS_TPL_CLOSE {
                depth -= 1;
                j += 1;
                continue;
            }
            if self.is_code(j) {
                match self.b(j) {
                    b'(' | b'[' | b'{' => depth += 1,
                    b')' | b']' | b'}' => {
                        depth -= 1;
                        if depth == 0 {
                            return Some(j);
                        }
                    }
                    _ => {}
                }
            }
            j += 1;
        }
        None
    }

    /// `shellCScript`: finds `'bash', ['-c', script]` (also `'sh', '-c', script`) in the arguments of a call and
    /// returns the untrusted read in the script.
    fn shell_c_script(&mut self, args: &[JsSpan]) -> Option<JsRef> {
        if !RE_JS_SHELL_ARG.is_match(trim_space(self.seg(args[0].from, args[0].to))) {
            return None;
        }
        let mut items = args[1..].to_vec();
        let first = self.seg(items[0].from, items[0].to);
        if trim_space(first).starts_with('[') {
            let open = items[0].from + first.find('[').unwrap();
            if let Some(end) = self.match_close(open)
                && end > open
            {
                items = self.split_args(open + 1, end);
            }
        }
        for (i, it) in items.iter().enumerate() {
            if RE_JS_DASH_C.is_match(trim_space(self.seg(it.from, it.to))) && i + 1 < items.len() {
                return self.untrusted_in(items[i + 1]);
            }
        }
        None
    }
}

/// `stripJSComments`: removes the `//` and `/* */` comments of an expression that are outside of strings.
fn strip_js_comments(s: &str) -> String {
    if !s.contains("//") && !s.contains("/*") {
        return s.to_string();
    }
    let b = s.as_bytes();
    let mut out: Vec<u8> = Vec::with_capacity(b.len());
    let mut quote = 0u8;
    let mut i = 0;
    while i < b.len() {
        let c = b[i];
        if quote != 0 {
            out.push(c);
            if c == b'\\' && i + 1 < b.len() {
                i += 1;
                out.push(b[i]);
            } else if c == quote {
                quote = 0;
            }
        } else if c == b'\'' || c == b'"' || c == b'`' {
            quote = c;
            out.push(c);
        } else if c == b'/' && i + 1 < b.len() && b[i + 1] == b'/' {
            while i < b.len() && b[i] != b'\n' {
                i += 1;
            }
            continue; // the line break stays
        } else if c == b'/' && i + 1 < b.len() && b[i + 1] == b'*' {
            let Some(end) = s[i + 2..].find("*/") else { return String::from_utf8_lossy(&out).into_owned() };
            i += end + 4;
            out.push(b' ');
            continue;
        } else {
            out.push(c);
        }
        i += 1;
    }
    String::from_utf8_lossy(&out).into_owned()
}

/// `jsScanDepth`: walks a piece of an expression and calls f for each byte that is outside of strings, with the
/// depth of the brackets in front of it. f returns false to stop.
fn js_scan_depth(s: &str, mut f: impl FnMut(usize, i32) -> bool) {
    let b = s.as_bytes();
    let (mut depth, mut quote) = (0i32, 0u8);
    let mut i = 0;
    while i < b.len() {
        let c = b[i];
        if quote != 0 {
            if c == b'\\' {
                i += 1;
            } else if c == quote {
                quote = 0;
            }
            i += 1;
            continue;
        }
        if c == b'/' && i + 1 < b.len() && (b[i + 1] == b'/' || b[i + 1] == b'*') {
            if b[i + 1] == b'/' {
                while i < b.len() && b[i] != b'\n' {
                    i += 1;
                }
            } else if let Some(end) = s[i + 2..].find("*/") {
                i += end + 3;
            } else {
                return;
            }
            i += 1;
            continue;
        }
        match c {
            b'\'' | b'"' | b'`' => {
                quote = c;
                i += 1;
                continue;
            }
            b'(' | b'[' | b'{' => {
                if !f(i, depth) {
                    return;
                }
                depth += 1;
                i += 1;
                continue;
            }
            b')' | b']' | b'}' => depth -= 1,
            _ => {}
        }
        if !f(i, depth) {
            return;
        }
        i += 1;
    }
}

/// `jsWrapped`: the parenthesis at the start of s is closed by the last byte of s.
fn js_wrapped(s: &str) -> bool {
    if s.is_empty() || !s.starts_with('(') || !s.ends_with(')') {
        return false;
    }
    let mut wrapped = true;
    js_scan_depth(s, |i, depth| {
        if depth == 0 && i < s.len() - 1 && i > 0 {
            wrapped = false; // the first parenthesis was closed before the end
            return false;
        }
        true
    });
    wrapped
}

/// `splitJSAlternatives`: splits s at the `||` and `??` that are outside of brackets and strings.
fn split_js_alternatives(s: &str) -> Vec<String> {
    let b = s.as_bytes();
    let mut out = Vec::new();
    let mut last = 0;
    js_scan_depth(s, |i, depth| {
        if depth == 0
            && i + 1 < b.len()
            && (&b[i..i + 2] == b"||" || &b[i..i + 2] == b"??")
            && (i == 0 || b[i - 1] != b[i])
        {
            out.push(s[last..i].to_string());
            last = i + 2;
        }
        true
    });
    out.push(s.get(last..).unwrap_or_default().to_string());
    out
}

/// `jsPassMethods`: the methods of a string that do not make the value harmless.
const JS_PASS_METHODS: &[&str] = &[
    "trim",
    "trimStart",
    "trimEnd",
    "toString",
    "toLowerCase",
    "toUpperCase",
    "slice",
    "substring",
    "substr",
    "normalize",
    "padStart",
    "padEnd",
    "concat",
    "repeat",
];

/// `jsValidatingRegex`: a JavaScript regular expression with the flags lets only a value of harmless characters
/// pass, as [`validating_regex`] judges a pattern of bash: each alternative at the top is anchored at both ends and
/// allows only such characters. The flag `m` lets `^` and `$` match at a line break, so `/^[a-z]+$/m` passes
/// `a\n;id`, and `v` gives classes a syntax of their own; neither validates. A class is checked here with the escapes
/// of JavaScript (`\d`, `\w`, `\-`) and the characters its ranges allow (`[0-z]` allows `;`), and handed on as a
/// class of one harmless letter.
fn js_validating_regex(pattern: &str, flags: &str) -> bool {
    if flags.contains(['m', 'v']) {
        return false;
    }
    let cs: Vec<char> = pattern.chars().collect();
    let mut out = String::with_capacity(pattern.len());
    let mut i = 0;
    while i < cs.len() {
        match cs[i] {
            '\\' => {
                out.extend(cs.get(i..i + 2).unwrap_or(&cs[i..]));
                i += 2;
            }
            '[' => {
                // the class ends at the first `]` that is not escaped; `[]` is an empty class
                let mut j = i + 1;
                while j < cs.len() && cs[j] != ']' {
                    j += if cs[j] == '\\' { 2 } else { 1 };
                }
                if j >= cs.len() || !js_class_safe(&cs[i + 1..j]) {
                    return false;
                }
                out.push_str("[a]");
                i = j + 1;
            }
            c => {
                out.push(c);
                i += 1;
            }
        }
    }
    validating_regex(&out, DEST_SHELL)
}

/// `jsClassSafe`: the inside of a class of a JavaScript regular expression allows only harmless characters. A range
/// allows every character between its ends, and an escape other than `\d`, `\w` or a punctuation mark is not known.
fn js_class_safe(cs: &[char]) -> bool {
    // a character, Some(None) for `\d` or `\w`, None for what is not known
    fn atom(cs: &[char], i: &mut usize) -> Option<Option<char>> {
        let c = cs[*i];
        *i += 1;
        if c != '\\' {
            return Some(Some(c));
        }
        let e = *cs.get(*i)?;
        *i += 1;
        match e {
            'd' | 'w' => Some(None),
            e if e.is_ascii_punctuation() => Some(Some(e)),
            _ => None,
        }
    }
    if cs.is_empty() || cs[0] == '^' {
        return false;
    }
    let mut i = 0;
    while i < cs.len() {
        let Some(lo) = atom(cs, &mut i) else { return false };
        if i + 1 < cs.len() && cs[i] == '-' {
            i += 1;
            let Some(hi) = atom(cs, &mut i) else { return false };
            let (Some(lo), Some(hi)) = (lo, hi) else { return false };
            if lo > hi || !(lo..=hi).all(|r| safe_char(r, false)) {
                return false;
            }
        } else if lo.is_some_and(|c| !safe_char(c, false)) {
            return false;
        }
    }
    true
}

/// A test with an anchored regular expression: group 1 is the pattern, 2 its flags and 3 what it tests.
static RE_JS_TEST_ANCHORED: GoRe = GoRe::new(|| go_regex(r"/(\^[^/\n]*\$)/([a-z]*)\s*\.\s*test\s*\(\s*([^)]+?)\s*\)"));
/// A match with an anchored regular expression: group 1 is what it tests, 2 the pattern and 3 its flags.
static RE_JS_MATCH_ANCHORED: GoRe =
    GoRe::new(|| go_regex(r#"([A-Za-z_$][A-Za-z0-9_$.\[\]'"]*)\s*\.\s*match(?:All)?\s*\(\s*/(\^[^/\n]*\$)/([a-z]*)"#));

static RE_JS_CALL: GoRe =
    GoRe::new(|| go_regex(r"(?:([A-Za-z_$][A-Za-z0-9_$]*)\s*\.\s*)?([A-Za-z_$][A-Za-z0-9_$]*)\s*\("));
static RE_JS_REQUIRE_CP: GoRe = GoRe::new(|| go_regex(r#"require\(\s*['"](?:node:)?child_process['"]\s*\)\s*\.\s*$"#));
static RE_JS_REQUIRE: GoRe = GoRe::new(|| {
    go_regex(
        r#"(?:(?:const|let|var)\s+(\{[^}]*\}|[A-Za-z_$][A-Za-z0-9_$]*)\s*=\s*(?:await\s+)?require\(\s*['"](?:node:)?child_process['"]\s*\)(?:\s*\.\s*([A-Za-z_$][A-Za-z0-9_$]*))?|import\s+(?:\*\s+as\s+([A-Za-z_$][A-Za-z0-9_$]*)|([A-Za-z_$][A-Za-z0-9_$]*)|(\{[^}]*\}))\s+from\s+['"](?:node:)?child_process['"])"#,
    )
});
static RE_JS_PROMISIFY: GoRe = GoRe::new(|| {
    go_regex(
        r"(?:const|let|var)\s+([A-Za-z_$][A-Za-z0-9_$]*)\s*=\s*(?:util\.)?promisify\(\s*(?:[A-Za-z_$][A-Za-z0-9_$]*\.)?(exec|execFile)\s*\)",
    )
});
/// A shell as a string of any quote ("sh", '/bin/bash', `zsh`): the name or a path that ends with it.
static RE_JS_SHELL_ARG: GoRe = GoRe::new(|| go_regex(&quoted_js(r#"(?:[^'"`\s]*/)?(?:ba|z|da|k|a)?sh"#)));
/// The option of a shell that takes the script, in any quote: -c, -lc, -ec.
static RE_JS_DASH_C: GoRe = GoRe::new(|| go_regex(&quoted_js("-[a-zA-Z]*c")));

/// `quotedJS`: the expression for a string literal of any quote that holds exactly what the expression says.
fn quoted_js(inner: &str) -> String {
    format!("^(?:'{inner}'|\"{inner}\"|`{inner}`)$")
}

/// `jsCPCalls`: the functions of child_process that start a program.
const JS_CP_CALLS: &[&str] = &["exec", "execSync", "execFile", "execFileSync", "spawn", "spawnSync"];

/// `jsSpan`: a range of the script.
#[derive(Debug, Clone, Copy)]
struct JsSpan {
    from: usize,
    to: usize,
}
