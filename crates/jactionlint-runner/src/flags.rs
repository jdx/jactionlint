//! The flags of `jactionlint run` and `jactionlint cache` as spf13/pflag parses them and prints their help.

use std::collections::HashSet;

/// The kind of value of a flag (`Value.Type()` in pflag).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum FlagType {
    Bool,
    String,
    StringArray,
    Int,
}

/// What a flag stores into.
pub(crate) enum Target<'a> {
    Bool(&'a mut bool),
    String(&'a mut String),
    StringArray(&'a mut Vec<String>),
    Int(&'a mut i64),
}

/// One flag of a set.
pub(crate) struct Flag<'a> {
    pub(crate) name: &'static str,
    pub(crate) shorthand: &'static str,
    pub(crate) usage: &'static str,
    pub(crate) def_value: String,
    pub(crate) no_opt_def_val: &'static str,
    pub(crate) target: Target<'a>,
}

impl Flag<'_> {
    fn ty(&self) -> FlagType {
        match self.target {
            Target::Bool(_) => FlagType::Bool,
            Target::String(_) => FlagType::String,
            Target::StringArray(_) => FlagType::StringArray,
            Target::Int(_) => FlagType::Int,
        }
    }

    /// The name in the messages of pflag: `-l, --list` or `--json`.
    fn display(&self) -> String {
        if self.shorthand.is_empty() {
            format!("--{}", self.name)
        } else {
            format!("-{}, --{}", self.shorthand, self.name)
        }
    }

    fn set(&mut self, value: &str, array_set: &mut HashSet<&'static str>) -> Result<(), String> {
        match &mut self.target {
            Target::Bool(b) => match parse_bool(value) {
                Some(v) => **b = v,
                None => {
                    return Err(format!(
                        "invalid argument {} for {} flag: strconv.ParseBool: parsing {}: invalid syntax",
                        go_quote(value),
                        go_quote(&self.display()),
                        go_quote(value)
                    ));
                }
            },
            Target::String(s) => **s = value.to_string(),
            Target::StringArray(a) => {
                // The first value replaces the default; later ones are appended.
                if array_set.insert(self.name) {
                    a.clear();
                }
                a.push(value.to_string());
            }
            Target::Int(i) => match parse_int(value) {
                Ok(v) => **i = v,
                Err(why) => {
                    return Err(format!(
                        "invalid argument {} for {} flag: strconv.ParseInt: parsing {}: {why}",
                        go_quote(value),
                        go_quote(&self.display()),
                        go_quote(value)
                    ));
                }
            },
        }
        Ok(())
    }

    /// `defaultIsZeroValue`.
    fn default_is_zero(&self) -> bool {
        match self.ty() {
            FlagType::Bool => self.def_value == "false",
            FlagType::String => self.def_value.is_empty(),
            FlagType::StringArray => self.def_value == "[]",
            FlagType::Int => self.def_value == "0",
        }
    }
}

fn go_quote(s: &str) -> String {
    jactionlint_core::gofmt::go_quote(s)
}

/// `strconv.ParseBool`.
fn parse_bool(s: &str) -> Option<bool> {
    match s {
        "1" | "t" | "T" | "TRUE" | "true" | "True" => Some(true),
        "0" | "f" | "F" | "FALSE" | "false" | "False" => Some(false),
        _ => None,
    }
}

/// `strconv.ParseInt(s, 0, 64)`, with the reason of its error.
fn parse_int(s: &str) -> Result<i64, &'static str> {
    let (neg, body) = match s.as_bytes().first() {
        Some(b'-') => (true, &s[1..]),
        Some(b'+') => (false, &s[1..]),
        _ => (false, s),
    };
    let (radix, digits, prefixed) = if let Some(d) = body.strip_prefix("0x").or_else(|| body.strip_prefix("0X")) {
        (16, d, true)
    } else if let Some(d) = body.strip_prefix("0o").or_else(|| body.strip_prefix("0O")) {
        (8, d, true)
    } else if let Some(d) = body.strip_prefix("0b").or_else(|| body.strip_prefix("0B")) {
        (2, d, true)
    } else if body.len() > 1 && body.starts_with('0') {
        (8, &body[1..], true)
    } else {
        (10, body, false)
    };
    // underscores are allowed only with a base prefix, between digits
    let clean: String = if prefixed {
        if digits.starts_with('_') && radix != 8 || digits.ends_with('_') || digits.contains("__") {
            return Err("invalid syntax");
        }
        digits.replace('_', "")
    } else {
        digits.to_string()
    };
    if clean.is_empty() || !clean.chars().all(|c| c.is_digit(radix)) {
        return Err("invalid syntax");
    }
    let mut v: i128 = 0;
    for c in clean.chars() {
        v = v * i128::from(radix) + i128::from(c.to_digit(radix).unwrap_or(0));
        if v > i128::from(i64::MAX) + 1 {
            return Err("value out of range");
        }
    }
    let v = if neg { -v } else { v };
    i64::try_from(v).map_err(|_| "value out of range")
}

/// `FlagSet`: the flags of a command in the order they were defined (SortFlags is false).
pub(crate) struct FlagSet<'a> {
    pub(crate) flags: Vec<Flag<'a>>,
    changed: HashSet<&'static str>,
    args: Vec<String>,
}

impl<'a> FlagSet<'a> {
    pub(crate) fn new() -> FlagSet<'a> {
        FlagSet { flags: Vec::new(), changed: HashSet::new(), args: Vec::new() }
    }

    fn add(
        &mut self,
        name: &'static str,
        shorthand: &'static str,
        usage: &'static str,
        def: String,
        target: Target<'a>,
    ) {
        let no_opt = if matches!(target, Target::Bool(_)) { "true" } else { "" };
        self.flags.push(Flag { name, shorthand, usage, def_value: def, no_opt_def_val: no_opt, target });
    }

    pub(crate) fn bool_p(
        &mut self,
        v: &'a mut bool,
        name: &'static str,
        short: &'static str,
        def: bool,
        usage: &'static str,
    ) {
        *v = def;
        self.add(name, short, usage, def.to_string(), Target::Bool(v));
    }

    pub(crate) fn string_p(
        &mut self,
        v: &'a mut String,
        name: &'static str,
        short: &'static str,
        def: &str,
        usage: &'static str,
    ) {
        *v = def.to_string();
        self.add(name, short, usage, def.to_string(), Target::String(v));
    }

    pub(crate) fn string_array_p(
        &mut self,
        v: &'a mut Vec<String>,
        name: &'static str,
        short: &'static str,
        usage: &'static str,
    ) {
        v.clear();
        self.add(name, short, usage, "[]".to_string(), Target::StringArray(v));
    }

    pub(crate) fn int_p(
        &mut self,
        v: &'a mut i64,
        name: &'static str,
        short: &'static str,
        def: i64,
        usage: &'static str,
    ) {
        *v = def;
        self.add(name, short, usage, def.to_string(), Target::Int(v));
    }

    /// Sets the value a flag takes when it is given without one (`NoOptDefVal`).
    pub(crate) fn set_no_opt_def_val(&mut self, name: &str, v: &'static str) {
        if let Some(f) = self.flags.iter_mut().find(|f| f.name == name) {
            f.no_opt_def_val = v;
        }
    }

    /// `Changed`.
    pub(crate) fn changed(&self, name: &str) -> bool {
        self.changed.contains(name)
    }

    /// `Args`: the arguments that are not flags.
    pub(crate) fn args(&self) -> &[String] {
        &self.args
    }

    fn set(&mut self, idx: usize, value: &str, arrays: &mut HashSet<&'static str>) -> Result<(), String> {
        let f = &mut self.flags[idx];
        f.set(value, arrays)?;
        self.changed.insert(f.name);
        Ok(())
    }

    /// `Parse`: the flags and the arguments, which may come in any order. `--` ends the flags.
    pub(crate) fn parse(&mut self, args: &[String]) -> Result<(), String> {
        let mut arrays: HashSet<&'static str> = HashSet::new();
        let mut i = 0;
        while i < args.len() {
            let s = &args[i];
            i += 1;
            if s.len() < 2 || !s.starts_with('-') {
                self.args.push(s.clone());
                continue;
            }
            if let Some(rest) = s.strip_prefix("--") {
                if rest.is_empty() {
                    self.args.extend(args[i..].iter().cloned());
                    break;
                }
                if rest.starts_with('-') || rest.starts_with('=') {
                    return Err(format!("bad flag syntax: {s}"));
                }
                let (name, value) = match rest.split_once('=') {
                    Some((n, v)) => (n, Some(v)),
                    None => (rest, None),
                };
                let Some(idx) = self.flags.iter().position(|f| f.name == name) else {
                    return Err(format!("unknown flag: --{name}"));
                };
                let f = &self.flags[idx];
                let v = if let Some(v) = value {
                    v.to_string()
                } else if !f.no_opt_def_val.is_empty() {
                    f.no_opt_def_val.to_string()
                } else if i < args.len() {
                    i += 1;
                    args[i - 1].clone()
                } else {
                    return Err(format!("flag needs an argument: {s}"));
                };
                self.set(idx, &v, &mut arrays)?;
                continue;
            }
            // shorthands: -abc, -jvalue, -j value, -j=value
            let mut shorts = &s[1..];
            while !shorts.is_empty() {
                let c = shorts.chars().next().unwrap_or('-');
                let cl = c.len_utf8();
                if c == '-' {
                    return Err(format!("bad flag syntax: {s}"));
                }
                let Some(idx) = self.flags.iter().position(|f| f.shorthand.chars().eq(std::iter::once(c))) else {
                    return Err(format!("unknown shorthand flag: {} in {s}", go_quote_rune(c)));
                };
                let f = &self.flags[idx];
                let rest = &shorts[cl..];
                let v;
                if let Some(after) = rest.strip_prefix('=') {
                    v = after.to_string();
                    shorts = "";
                } else if !f.no_opt_def_val.is_empty() {
                    v = f.no_opt_def_val.to_string();
                    shorts = rest;
                } else if !rest.is_empty() {
                    v = rest.to_string();
                    shorts = "";
                } else if i < args.len() {
                    v = args[i].clone();
                    i += 1;
                    shorts = "";
                } else {
                    return Err(format!("flag needs an argument: {} in {s}", go_quote_rune(c)));
                }
                self.set(idx, &v, &mut arrays)?;
            }
        }
        Ok(())
    }

    /// `FlagUsages`: the help of the flags, aligned like pflag aligns it.
    pub(crate) fn usages(&self) -> String {
        let mut lines: Vec<String> = Vec::new();
        let mut maxlen = 0;
        for f in &self.flags {
            let mut line = if f.shorthand.is_empty() {
                format!("      --{}", f.name)
            } else {
                format!("  -{}, --{}", f.shorthand, f.name)
            };
            let varname = match f.ty() {
                FlagType::Bool => "",
                FlagType::String => "string",
                FlagType::StringArray => "stringArray",
                FlagType::Int => "int",
            };
            if !varname.is_empty() {
                line.push(' ');
                line.push_str(varname);
            }
            if !f.no_opt_def_val.is_empty() {
                match f.ty() {
                    FlagType::String => line.push_str(&format!("[=\"{}\"]", f.no_opt_def_val)),
                    FlagType::Bool => {
                        if f.no_opt_def_val != "true" {
                            line.push_str(&format!("[={}]", f.no_opt_def_val));
                        }
                    }
                    _ => line.push_str(&format!("[={}]", f.no_opt_def_val)),
                }
            }
            line.push('\0');
            maxlen = maxlen.max(line.len());
            line.push_str(f.usage);
            if !f.default_is_zero() {
                if f.ty() == FlagType::String {
                    line.push_str(&format!(" (default {})", go_quote(&f.def_value)));
                } else {
                    line.push_str(&format!(" (default {})", f.def_value));
                }
            }
            lines.push(line);
        }
        let mut out = String::new();
        for line in lines {
            let sidx = line.find('\0').unwrap_or(line.len());
            let spacing = " ".repeat(maxlen - sidx);
            out.push_str(&format!("{} {spacing} {}\n", &line[..sidx], &line[sidx + 1..]));
        }
        out
    }
}

/// `%q` of a rune.
fn go_quote_rune(c: char) -> String {
    let q = go_quote(&c.to_string());
    format!("'{}'", q[1..q.len() - 1].replace("\\\"", "\"").replace('\'', "\\'"))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn parses_like_pflag() {
        let (mut list, mut jobs, mut event, mut par, mut ctr) = (false, Vec::new(), String::new(), 0, String::new());
        let mut fs = FlagSet::new();
        fs.bool_p(&mut list, "list", "l", false, "list");
        fs.string_array_p(&mut jobs, "job", "j", "job");
        fs.string_p(&mut event, "event", "e", "push", "event");
        fs.int_p(&mut par, "parallel", "", 1, "parallel");
        fs.string_p(&mut ctr, "container", "", "", "container");
        fs.set_no_opt_def_val("container", "default");
        let args: Vec<String> =
            ["-lj", "a", "wf", "--job=b", "-e", "pull_request", "--parallel", "0x10", "--container", "x", "--", "-y"]
                .iter()
                .map(|s| s.to_string())
                .collect();
        fs.parse(&args).unwrap();
        assert!(fs.changed("list"));
        assert_eq!(fs.args(), ["wf", "x", "-y"]);
        drop(fs);
        assert!(list);
        assert_eq!(jobs, ["a", "b"]);
        assert_eq!(event, "pull_request");
        assert_eq!(par, 16);
        assert_eq!(ctr, "default");
    }

    #[test]
    fn errors_like_pflag() {
        let (mut list, mut par) = (false, 0);
        let mut fs = FlagSet::new();
        fs.bool_p(&mut list, "list", "l", false, "list");
        fs.int_p(&mut par, "parallel", "", 1, "parallel");
        let e =
            |fs: &mut FlagSet, a: &[&str]| fs.parse(&a.iter().map(|s| s.to_string()).collect::<Vec<_>>()).unwrap_err();
        assert_eq!(e(&mut fs, &["--nope"]), "unknown flag: --nope");
        assert_eq!(e(&mut fs, &["-x"]), "unknown shorthand flag: 'x' in -x");
        assert_eq!(e(&mut fs, &["--parallel"]), "flag needs an argument: --parallel");
        assert_eq!(
            e(&mut fs, &["--parallel=a"]),
            "invalid argument \"a\" for \"--parallel\" flag: strconv.ParseInt: parsing \"a\": invalid syntax"
        );
        assert_eq!(
            e(&mut fs, &["--list=maybe"]),
            "invalid argument \"maybe\" for \"-l, --list\" flag: strconv.ParseBool: parsing \"maybe\": invalid syntax"
        );
    }
}
