//! What `yaml.Node.Decode` of yaml.v4 does when v2 decodes the configuration into its Go structs
//! (internal/libyaml/constructor.go): which values each Go type accepts, and the errors it collects. v2 reports the
//! collected errors as `yaml: construct errors: line 1: cannot construct !!str `abc` into bool; line 3: ...`, so
//! the port follows the same rules and names the Go types in the messages.

use std::collections::HashMap;
use std::rc::Rc;

use jactionlint_core::gofmt::{go_format_float, go_parse_float, go_quote};
use jactionlint_yaml::{Kind, Node, NodeRef};

/// The Go value of a scalar (`resolve` in resolver.go).
#[derive(Debug, Clone, PartialEq)]
pub enum Scalar {
    Null,
    Bool(bool),
    /// A Go `int` (or `int64`, the same on 64-bit platforms).
    Int(i64),
    /// A `uint64`, for a value above the range of `int64`.
    Uint(u64),
    Float(f64),
    Str(String),
    /// A `time.Time`, kept as written.
    Timestamp(String),
    /// The merge key `<<`.
    Merge,
}

/// `strconv.ParseInt(s, 0, 64)`, then `strconv.ParseUint(s, 0, 64)`.
pub fn parse_go_int(s: &str) -> Option<Scalar> {
    let (neg, rest) = match s.as_bytes().first() {
        Some(b'+') => (false, &s[1..]),
        Some(b'-') => (true, &s[1..]),
        _ => (false, s),
    };
    if let Some(u) = parse_go_uint(rest) {
        if neg && u <= 1 << 63 {
            return Some(Scalar::Int((u as i128).wrapping_neg() as i64));
        }
        if !neg && u < 1 << 63 {
            return Some(Scalar::Int(u as i64));
        }
    }
    parse_go_uint(s).map(Scalar::Uint)
}

fn parse_go_uint(s: &str) -> Option<u64> {
    let b = s.as_bytes();
    let (base, digits): (u64, &[u8]) = match b {
        [] => return None,
        [b'0', p, ..] if b.len() >= 3 && p.eq_ignore_ascii_case(&b'b') => (2, &b[2..]),
        [b'0', p, ..] if b.len() >= 3 && p.eq_ignore_ascii_case(&b'o') => (8, &b[2..]),
        [b'0', p, ..] if b.len() >= 3 && p.eq_ignore_ascii_case(&b'x') => (16, &b[2..]),
        [b'0', ..] => (8, &b[1..]),
        _ => (10, b),
    };
    let mut n: u64 = 0;
    for &c in digits {
        let d = match c {
            b'0'..=b'9' => c - b'0',
            b'a'..=b'z' | b'A'..=b'Z' => c.to_ascii_lowercase() - b'a' + 10,
            _ => return None,
        };
        if u64::from(d) >= base {
            return None;
        }
        n = n.checked_mul(base)?.checked_add(u64::from(d))?;
    }
    Some(n)
}

/// The resolved value of a scalar node. The tag of the node is the one jactionlint-yaml resolved, like the tag yaml.v4
/// puts in the node.
pub fn scalar(n: &Node) -> Scalar {
    match n.tag.as_str() {
        "!!null" => Scalar::Null,
        "!!bool" => Scalar::Bool(matches!(n.value.as_str(), "true" | "True" | "TRUE")),
        "!!int" => parse_go_int(&n.value.replace('_', "")).unwrap_or_else(|| Scalar::Str(n.value.clone())),
        "!!float" => Scalar::Float(parse_yaml_float(&n.value)),
        "!!timestamp" => Scalar::Timestamp(n.value.clone()),
        "!!merge" => Scalar::Merge,
        _ => Scalar::Str(n.value.clone()),
    }
}

fn parse_yaml_float(s: &str) -> f64 {
    match s {
        ".nan" | ".NaN" | ".NAN" => f64::NAN,
        ".inf" | ".Inf" | ".INF" | "+.inf" | "+.Inf" | "+.INF" => f64::INFINITY,
        "-.inf" | "-.Inf" | "-.INF" => f64::NEG_INFINITY,
        "-0" | "-0.0" => -0.0,
        _ => go_parse_float(&s.replace('_', "")).or_else(|_| go_parse_float(s)).unwrap_or(0.0),
    }
}

/// The short tag of a node in the messages (`shortTag`): `!!seq`, `!!map` or the tag of a scalar.
fn tag_of(n: &Node) -> String {
    match n.kind {
        Kind::Sequence => "!!seq".to_string(),
        Kind::Mapping => "!!map".to_string(),
        _ if n.tag.is_empty() => "!!str".to_string(),
        _ => n.tag.clone(),
    }
}

/// Collects the errors of one decode, as the `Constructor` of yaml.v4 does.
#[derive(Debug, Default)]
pub struct Ctor {
    pub errors: Vec<String>,
    /// The error which stopped the decode (`Fail`), which yaml.v4 returns alone instead of the collected errors.
    pub failed: Option<String>,
    /// The node of the anchor of each recursive alias of the document, by the address of the [`Kind::Alias`] node
    /// which stands for it (see [`Ctor::for_document`]).
    anchors: Rc<HashMap<*const Node, NodeRef>>,
    /// The recursive aliases whose nodes are being decoded (`aliases` of the `Constructor`).
    expanding: Vec<*const Node>,
}

impl Ctor {
    /// A constructor for the nodes of the document whose root node is given, which follows its recursive aliases as
    /// yaml.v4 does. [`jactionlint_yaml::load`] replaces every other alias by the node of its anchor already; an
    /// alias inside the node of its own anchor stays a [`Kind::Alias`] node, which a constructor without the
    /// document cannot follow.
    pub fn for_document(root: &NodeRef) -> Ctor {
        let mut anchors = HashMap::new();
        // The anchor of a recursive alias is the closest node around it with the name of the anchor, where the alias is
        // written: the first time the walk in the order of the document meets it. A node met again (it is the node of
        // an alias) is not walked again, so that the walk stays linear.
        let mut seen = std::collections::HashSet::new();
        let mut around: Vec<NodeRef> = Vec::new();
        let mut todo: Vec<(NodeRef, usize)> = vec![(root.clone(), 0)];
        while let Some((n, depth)) = todo.pop() {
            if !seen.insert(Rc::as_ptr(&n)) {
                continue;
            }
            around.truncate(depth);
            if n.kind == Kind::Alias {
                if let Some(a) = around.iter().rev().find(|a| a.anchor == n.alias) {
                    anchors.insert(Rc::as_ptr(&n), a.clone());
                }
                continue;
            }
            todo.extend(n.content.iter().rev().map(|c| (c.clone(), depth + 1)));
            around.push(n);
        }
        Ctor { anchors: Rc::new(anchors), ..Ctor::default() }
    }

    /// A constructor for another decode of nodes of the same document (`yaml.Node.Decode`): its errors and the
    /// aliases it follows are its own.
    pub fn nested(&self) -> Ctor {
        Ctor { anchors: self.anchors.clone(), ..Ctor::default() }
    }

    /// The node of the anchor of a recursive alias, when the constructor knows the document.
    pub fn alias_target(&self, n: &Node) -> Option<NodeRef> {
        self.anchors.get(&(n as *const Node)).cloned()
    }

    /// `alias`: decodes the node of the anchor of a recursive alias with `decode`. Decoding the alias again inside
    /// that node stops the decode (a `Fail`, see [`Ctor::failed`]), as does an alias the constructor cannot follow.
    /// `None` when it stopped, which it does at once after an earlier stop, so that a decode never goes round in a
    /// loop.
    pub fn alias<R>(&mut self, n: &Node, decode: impl FnOnce(&mut Ctor, &Node) -> R) -> Option<R> {
        if self.failed.is_some() {
            return None;
        }
        let key = n as *const Node;
        let target = self.alias_target(n).filter(|_| !self.expanding.contains(&key));
        let Some(target) = target else {
            self.failed = Some(format!(
                "go-yaml load error in composer at L{}.C{}: anchor '{}' value contains itself",
                n.line, n.column, n.alias
            ));
            return None;
        };
        self.expanding.push(key);
        let r = decode(self, &target);
        self.expanding.pop();
        Some(r)
    }

    /// Decodes the node with `decode`, or the node of its anchor with [`Ctor::alias`] when it is a recursive alias:
    /// yaml.v4 follows an alias before it looks at the type it decodes into, `UnmarshalYAML` methods included.
    pub fn follow<R: Default>(&mut self, n: &Node, decode: impl FnOnce(&mut Ctor, &Node) -> R) -> R {
        if n.kind == Kind::Alias { self.alias(n, decode).unwrap_or_default() } else { decode(self, n) }
    }

    /// `tagError`: `line N: cannot construct !!str `abc` into bool`.
    pub fn type_error(&mut self, n: &Node, go_type: &str) {
        let tag = tag_of(n);
        let value = if tag == "!!seq" || tag == "!!map" {
            String::new()
        } else if n.value.len() > 10 {
            let mut end = 7;
            while !n.value.is_char_boundary(end) {
                end -= 1;
            }
            format!(" `{}...`", &n.value[..end])
        } else {
            format!(" `{}`", n.value)
        };
        self.errors.push(format!("line {}: cannot construct {tag}{value} into {go_type}", n.line));
    }

    /// The error of an `UnmarshalYAML` method, which yaml.v4 locates at the node.
    pub fn custom_error(&mut self, n: &Node, msg: impl std::fmt::Display) {
        self.errors.push(format!("line {}: {msg}", n.line));
    }

    /// The error which stopped the decode, which yaml.v4 returns alone, or else the message of `*LoadErrors` when
    /// anything failed.
    pub fn result(self) -> Result<(), String> {
        if let Some(e) = self.failed {
            return Err(e);
        }
        if self.errors.is_empty() { Ok(()) } else { Err(format!("yaml: construct errors: {}", self.errors.join("; "))) }
    }

    /// The check of yaml.v4 for keys written twice in a mapping, done before the mapping is decoded. It returns
    /// false when a key is a duplicate.
    pub fn unique_keys(&mut self, n: &Node) -> bool {
        let before = self.errors.len();
        let c = &n.content;
        for i in (0..c.len()).step_by(2) {
            for j in (i + 2..c.len()).step_by(2) {
                let (ni, nj) = (&c[i], &c[j]);
                if ni.kind == nj.kind && ni.value == nj.value {
                    self.errors.push(format!(
                        "line {}: mapping key {} already defined at line {}",
                        nj.line,
                        go_quote(&nj.value),
                        ni.line
                    ));
                }
            }
        }
        self.errors.len() == before
    }

    /// Decodes into a Go `string` (or a type based on it). `None` when the node is null or the value is an error.
    pub fn string(&mut self, n: &Node, go_type: &str) -> Option<String> {
        if n.kind == Kind::Alias {
            return self.alias(n, |c, t| c.string(t, go_type)).flatten();
        }
        if n.kind != Kind::Scalar {
            self.type_error(n, go_type);
            return None;
        }
        match scalar(n) {
            Scalar::Null | Scalar::Merge => None,
            Scalar::Timestamp(_) => {
                self.type_error(n, go_type);
                None
            }
            _ => Some(n.value.clone()),
        }
    }

    /// Decodes into a Go `bool`.
    pub fn bool(&mut self, n: &Node) -> Option<bool> {
        if n.kind == Kind::Alias {
            return self.alias(n, |c, t| c.bool(t)).flatten();
        }
        if n.kind != Kind::Scalar {
            self.type_error(n, "bool");
            return None;
        }
        match scalar(n) {
            Scalar::Null | Scalar::Merge => None,
            Scalar::Bool(b) => Some(b),
            Scalar::Str(s) => match s.as_str() {
                "y" | "Y" | "yes" | "Yes" | "YES" | "on" | "On" | "ON" => Some(true),
                "n" | "N" | "no" | "No" | "NO" | "off" | "Off" | "OFF" => Some(false),
                _ => {
                    self.type_error(n, "bool");
                    None
                }
            },
            _ => {
                self.type_error(n, "bool");
                None
            }
        }
    }

    /// Decodes into a Go `int`.
    pub fn int(&mut self, n: &Node) -> Option<i64> {
        if n.kind == Kind::Alias {
            return self.alias(n, |c, t| c.int(t)).flatten();
        }
        if n.kind != Kind::Scalar {
            self.type_error(n, "int");
            return None;
        }
        match scalar(n) {
            Scalar::Null | Scalar::Merge => None,
            Scalar::Int(i) => Some(i),
            Scalar::Float(f)
                if (-9.223_372_036_854_776e18..9.223_372_036_854_776e18).contains(&f) && f == (f as i64) as f64 =>
            {
                Some(f as i64)
            }
            _ => {
                self.type_error(n, "int");
                None
            }
        }
    }

    /// Decodes into a Go `float64`.
    pub fn float(&mut self, n: &Node) -> Option<f64> {
        if n.kind == Kind::Alias {
            return self.alias(n, |c, t| c.float(t)).flatten();
        }
        if n.kind != Kind::Scalar {
            self.type_error(n, "float64");
            return None;
        }
        match scalar(n) {
            Scalar::Null | Scalar::Merge => None,
            Scalar::Int(i) => Some(i as f64),
            Scalar::Uint(u) => Some(u as f64),
            Scalar::Float(f) => Some(f),
            _ => {
                self.type_error(n, "float64");
                None
            }
        }
    }

    /// Decodes into a `time.Duration`, in nanoseconds.
    pub fn duration(&mut self, n: &Node) -> Option<i64> {
        if n.kind == Kind::Alias {
            return self.alias(n, |c, t| c.duration(t)).flatten();
        }
        if n.kind != Kind::Scalar {
            self.type_error(n, "time.Duration");
            return None;
        }
        match scalar(n) {
            Scalar::Null | Scalar::Merge => None,
            Scalar::Str(s) => parse_duration(&s).or_else(|| {
                self.type_error(n, "time.Duration");
                None
            }),
            Scalar::Int(0) => Some(0),
            // constructFloat sets a whole float as nanoseconds: it does not know about durations
            Scalar::Float(f)
                if (-9.223_372_036_854_776e18..9.223_372_036_854_776e18).contains(&f) && f == (f as i64) as f64 =>
            {
                Some(f as i64)
            }
            _ => {
                self.type_error(n, "time.Duration");
                None
            }
        }
    }

    /// Decodes into a `[]string`. `None` when the node is null or not a sequence. An item which is an error is left
    /// out, as yaml.v4 does.
    pub fn strings(&mut self, n: &Node) -> Option<Vec<String>> {
        if n.kind == Kind::Alias {
            return self.alias(n, |c, t| c.strings(t)).flatten();
        }
        match n.kind {
            Kind::Sequence => Some(n.content.iter().filter_map(|c| self.string(c, "string")).collect()),
            Kind::Scalar if n.is_null() => None,
            _ => {
                self.type_error(n, "[]string");
                None
            }
        }
    }

    /// Checks a node which decodes into a struct or a map: `Some(pairs)` for a mapping, `None` for null or an error.
    pub fn mapping<'a>(&mut self, n: &'a Node, go_type: &str) -> Option<Vec<(&'a Node, &'a Node)>> {
        match n.kind {
            Kind::Mapping => {
                if !self.unique_keys(n) {
                    return None;
                }
                Some(n.content.chunks(2).filter(|p| p.len() == 2).map(|p| (&*p[0], &*p[1])).collect())
            }
            Kind::Scalar if n.is_null() => None,
            _ => {
                self.type_error(n, go_type);
                None
            }
        }
    }

    /// The key of a mapping decoded into a struct field or a `map[string]T`.
    pub fn key(&mut self, k: &Node) -> Option<String> {
        self.string(k, "string")
    }

    /// Checks a node which decodes into a slice of a type: `Some(items)` for a sequence.
    pub fn sequence<'a>(&mut self, n: &'a Node, go_type: &str) -> Option<&'a [jactionlint_yaml::NodeRef]> {
        match n.kind {
            Kind::Sequence => Some(&n.content),
            Kind::Scalar if n.is_null() => None,
            _ => {
                self.type_error(n, go_type);
                None
            }
        }
    }
}

/// `time.ParseDuration`, in nanoseconds.
pub fn parse_duration(s: &str) -> Option<i64> {
    let orig = s;
    let mut s = s;
    let mut neg = false;
    if let Some(c) = s.chars().next()
        && (c == '-' || c == '+')
    {
        neg = c == '-';
        s = &s[1..];
    }
    if s == "0" {
        return Some(0);
    }
    if s.is_empty() {
        return None;
    }
    let _ = orig;
    let mut d: u64 = 0;
    while !s.is_empty() {
        let b = s.as_bytes();
        if !(b[0] == b'.' || b[0].is_ascii_digit()) {
            return None;
        }
        let int_len = b.iter().take_while(|c| c.is_ascii_digit()).count();
        let pre = int_len > 0;
        let mut v: u64 = 0;
        for &c in &b[..int_len] {
            if v > (1 << 63) / 10 {
                return None;
            }
            v = v * 10 + u64::from(c - b'0');
            if v > 1 << 63 {
                return None;
            }
        }
        s = &s[int_len..];
        let mut f: u64 = 0;
        let mut scale: f64 = 1.0;
        let mut post = false;
        if let Some(rest) = s.strip_prefix('.') {
            s = rest;
            let frac_len = s.bytes().take_while(|c| c.is_ascii_digit()).count();
            let mut overflow = false;
            for &c in &s.as_bytes()[..frac_len] {
                if overflow {
                    continue;
                }
                if f > (1 << 63) / 10 {
                    overflow = true;
                    continue;
                }
                let y = f * 10 + u64::from(c - b'0');
                if y > 1 << 63 {
                    overflow = true;
                    continue;
                }
                f = y;
                scale *= 10.0;
            }
            post = frac_len > 0;
            s = &s[frac_len..];
        }
        if !pre && !post {
            return None;
        }
        let unit_len = s.bytes().take_while(|&c| c != b'.' && !c.is_ascii_digit()).count();
        if unit_len == 0 {
            return None;
        }
        let unit: u64 = match &s[..unit_len] {
            "ns" => 1,
            "us" | "µs" | "μs" => 1_000,
            "ms" => 1_000_000,
            "s" => 1_000_000_000,
            "m" => 60_000_000_000,
            "h" => 3_600_000_000_000,
            _ => return None,
        };
        s = &s[unit_len..];
        if v > (1 << 63) / unit {
            return None;
        }
        v *= unit;
        if f > 0 {
            v += (f as f64 * (unit as f64 / scale)) as u64;
            if v > 1 << 63 {
                return None;
            }
        }
        // Go adds in uint64, which wraps: two components of 1<<63 sum to 0, which time.ParseDuration accepts
        d = d.wrapping_add(v);
        if d > 1 << 63 {
            return None;
        }
    }
    if neg {
        return Some((d as i128).wrapping_neg() as i64);
    }
    if d > (1 << 63) - 1 {
        return None;
    }
    Some(d as i64)
}

/// A value decoded into `any`: what the options of a rule are before they are checked.
#[derive(Debug, Clone, PartialEq)]
pub enum Any {
    Null,
    Bool(bool),
    Int(i64),
    Uint(u64),
    Float(f64),
    Str(String),
    Timestamp(String),
    Seq(Vec<Any>),
    /// A `map[string]any`: every key is a string.
    StrMap(Vec<(String, Any)>),
    /// A `map[any]any`.
    NonStrMap(Vec<(Any, Any)>),
}

impl Ctor {
    /// Decodes into `any`. Like yaml.v4, a mapping whose keys are all strings is a `map[string]any`, and the
    /// mappings of a merge key (`<<: {a: 1}`, `<<: [*a, *b]`) add their entries to the mapping which has it.
    pub fn any(&mut self, n: &Node) -> Any {
        if self.failed.is_some() {
            return Any::Null;
        }
        match n.kind {
            Kind::Alias => self.alias(n, |c, t| c.any(t)).unwrap_or(Any::Null),
            Kind::Sequence => Any::Seq(n.content.iter().map(|c| self.any(c)).collect()),
            Kind::Mapping => {
                let string_keys = n
                    .content
                    .chunks(2)
                    .filter(|p| p.len() == 2)
                    .all(|p| p[0].kind == Kind::Scalar && matches!(p[0].tag.as_str(), "!!str" | "!!merge" | ""));
                let mut m: Vec<(Any, Any)> = Vec::new();
                if !self.mapping_entries(n, string_keys, &mut m, false) {
                    return Any::Null;
                }
                if string_keys {
                    Any::StrMap(
                        m.into_iter()
                            .map(|(k, v)| match k {
                                Any::Str(k) => (k, v),
                                k => (k.go_v(), v),
                            })
                            .collect(),
                    )
                } else {
                    Any::NonStrMap(m)
                }
            }
            _ => match scalar(n) {
                Scalar::Null | Scalar::Merge => Any::Null,
                Scalar::Bool(b) => Any::Bool(b),
                Scalar::Int(i) => Any::Int(i),
                Scalar::Uint(u) => Any::Uint(u),
                Scalar::Float(f) => Any::Float(f),
                Scalar::Str(s) => Any::Str(s),
                Scalar::Timestamp(s) => Any::Timestamp(s),
            },
        }
    }
}

impl Ctor {
    /// The key of an entry of a mapping decoded into `any`: the text of a scalar in a `map[string]any`.
    fn any_key(&mut self, k: &Node, string_keys: bool) -> Any {
        if string_keys && k.kind == Kind::Scalar { Any::Str(k.value.clone()) } else { self.any(k) }
    }

    /// `mapping` and `merge` of yaml.v4 for a mapping decoded into `any`: adds the entries of the mapping to `out`,
    /// then those of the mappings of its merge key. When `merging`, a key already in `out` keeps its value, so the
    /// keys of the mapping which has the merge key and the mappings merged first win. False when the keys of the
    /// mapping are not unique or the decode failed.
    fn mapping_entries(&mut self, n: &Node, string_keys: bool, out: &mut Vec<(Any, Any)>, merging: bool) -> bool {
        if !self.unique_keys(n) {
            return false;
        }
        let mut merge = None;
        for p in n.content.chunks(2).filter(|p| p.len() == 2) {
            if p[0].kind == Kind::Scalar && p[0].tag == "!!merge" {
                merge = Some(&*p[1]);
                continue;
            }
            let k = self.any_key(&p[0], string_keys);
            let i = out.iter().position(|(e, _)| *e == k);
            if merging && i.is_some() {
                continue;
            }
            let v = self.any(&p[1]);
            match i {
                Some(i) => out[i].1 = v,
                None => out.push((k, v)),
            }
        }
        let Some(merge) = merge else { return self.failed.is_none() };
        let want_map = |c: &mut Ctor, m: &Node| {
            c.failed.get_or_insert_with(|| {
                format!(
                    "go-yaml load error in constructor at L{}.C{}: map merge requires map or sequence of maps as the value",
                    m.line, m.column
                )
            });
            false
        };
        // A recursive alias in the merge is followed: its node is a mapping which contains the alias, so decoding it
        // stops when it meets the alias again
        let merge_one = |c: &mut Ctor, m: &Node, out: &mut Vec<(Any, Any)>| match m.kind {
            Kind::Mapping => c.mapping_entries(m, string_keys, out, true),
            Kind::Alias => match c.alias_target(m) {
                Some(t) if t.kind != Kind::Mapping => want_map(c, &t),
                _ => c.alias(m, |c, t| c.mapping_entries(t, string_keys, out, true)).unwrap_or(false),
            },
            _ => want_map(c, m),
        };
        match merge.kind {
            Kind::Sequence => {
                for m in &merge.content {
                    if !merge_one(self, m, out) {
                        return false;
                    }
                }
                true
            }
            _ => merge_one(self, merge, out),
        }
    }
}

/// Formats a float64 like Go's `%v`: the shortest representation, with an exponent from 1e21 and below 1e-4.
pub fn go_v_float(f: f64) -> String {
    if f.is_nan() {
        return "NaN".to_string();
    }
    if f.is_infinite() {
        return if f > 0.0 { "+Inf" } else { "-Inf" }.to_string();
    }
    go_format_float(f)
}

impl Any {
    /// Go's `%v` of the value.
    pub fn go_v(&self) -> String {
        match self {
            Any::Null => "<nil>".to_string(),
            Any::Bool(b) => b.to_string(),
            Any::Int(i) => i.to_string(),
            Any::Uint(u) => u.to_string(),
            Any::Float(f) => go_v_float(*f),
            Any::Str(s) => s.clone(),
            Any::Timestamp(s) => timestamp_v(s),
            Any::Seq(items) => format!("[{}]", items.iter().map(Any::go_v).collect::<Vec<_>>().join(" ")),
            Any::StrMap(m) => {
                let mut m: Vec<_> = m.iter().collect();
                m.sort_by(|a, b| a.0.cmp(&b.0));
                format!("map[{}]", m.iter().map(|(k, v)| format!("{k}:{}", v.go_v())).collect::<Vec<_>>().join(" "))
            }
            Any::NonStrMap(m) => {
                format!(
                    "map[{}]",
                    m.iter().map(|(k, v)| format!("{}:{}", k.go_v(), v.go_v())).collect::<Vec<_>>().join(" ")
                )
            }
        }
    }
}

/// `%v` of the `time.Time` of a timestamp of the form YYYY-MM-DD, the usual one in configuration files.
fn timestamp_v(s: &str) -> String {
    if s.len() == 10 && s.as_bytes()[4] == b'-' && s.as_bytes()[7] == b'-' {
        return format!("{s} 00:00:00 +0000 UTC");
    }
    s.to_string()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn durations() {
        for (s, want) in [
            ("1h", Some(3_600_000_000_000)),
            ("1.5h", Some(5_400_000_000_000)),
            ("300ms", Some(300_000_000)),
            ("-1m", Some(-60_000_000_000)),
            ("0", Some(0)),
            ("1h30m", Some(5_400_000_000_000)),
            ("", None),
            ("abc", None),
            ("5", None),
            (".s", None),
            ("1d", None),
            ("9223372036854775807ns1ns", None),
            ("9223372036854775808ns1ns", None),
            // time.ParseDuration returns 0 and no error for these
            ("9223372036854775808ns9223372036854775808ns", Some(0)),
            ("-9223372036854775808ns9223372036854775808ns", Some(0)),
        ] {
            assert_eq!(parse_duration(s), want, "{s}");
        }
    }

    #[test]
    fn ints() {
        assert_eq!(parse_go_int("010"), Some(Scalar::Int(8)));
        assert_eq!(parse_go_int("0x10"), Some(Scalar::Int(16)));
        assert_eq!(parse_go_int("-9223372036854775808"), Some(Scalar::Int(i64::MIN)));
        assert_eq!(parse_go_int("9223372036854775808"), Some(Scalar::Uint(1 << 63)));
        assert_eq!(parse_go_int("99999999999999999999"), None);
    }

    #[test]
    fn values_like_go() {
        let doc = jactionlint_yaml::load("a: [1, x, {b: 2.5}, true, ~]\n").unwrap();
        let mut c = Ctor::default();
        let v = c.any(&doc.root.content[0].content[1]);
        assert_eq!(v.go_v(), "[1 x map[b:2.5] true <nil>]");
    }
}
