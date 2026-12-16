//! The port of repo_files.go: the small configuration files of the repository which decide whether an install
//! command is safe (`.npmrc`, `package.json`, `bunfig.toml`, `.yarnrc.yml`), and the directories whose files apply to
//! a command of a script (`commandDirs`).
//!
//! Paths are joined as Go's `path/filepath` does on Unix: [`go_join`] cleans the joined path. [`go_is_abs`] and
//! [`go_is_local`] are `filepath.IsAbs` and `filepath.IsLocal` of the platform, so that a directory outside the
//! repository is not read on Windows either.

use std::collections::HashMap;
use std::sync::LazyLock;

use jactionlint_core::gofmt::go_equal_fold;
use jactionlint_shell::runscript::{Command, Script};
use jactionlint_workflow::ast::{Str, go_space};
use regex::Regex;
use serde::de::{Deserialize, Deserializer, MapAccess, SeqAccess, Visitor};

/// `repoFileLimit`: a larger file is "not there".
const REPO_FILE_LIMIT: u64 = 1 << 20;

/// `repoFiles`: reads the files of the repository, each once. A file that does not exist, cannot be read or is larger
/// than 1 MiB is "not there": a rule that cannot tell stays quiet.
#[derive(Default)]
pub struct RepoFiles {
    cache: HashMap<String, Option<String>>,
}

impl RepoFiles {
    /// `read`: the content of the file. Bytes which are not UTF-8 are read as U+FFFD, as Go's regular expressions and
    /// encoding/json see them.
    pub fn read(&mut self, path: &str) -> Option<&str> {
        self.cache
            .entry(path.to_string())
            .or_insert_with(|| {
                let st = std::fs::metadata(path).ok()?;
                if !st.is_file() || st.len() > REPO_FILE_LIMIT {
                    return None;
                }
                let b = std::fs::read(path).ok()?;
                Some(String::from_utf8_lossy(&b).into_owned())
            })
            .as_deref()
    }

    /// `npmrc`: the settings of the `.npmrc` of the directory, `None` when it has none. See [`parse_npmrc`].
    pub fn npmrc(&mut self, dir: &str) -> Option<HashMap<String, String>> {
        self.read(&go_join(dir, ".npmrc")).map(parse_npmrc)
    }

    /// `packageJSON`: the package.json of the directory, `None` when it has none or it is not valid JSON.
    pub fn package_json(&mut self, dir: &str) -> Option<PackageJson> {
        self.read(&go_join(dir, "package.json")).and_then(PackageJson::parse)
    }
}

/// `parseNpmrc`: the last assignment of a key wins, a key without a value is true, and keys are written with dashes
/// (`ignore_scripts` is the same as `ignore-scripts`).
pub fn parse_npmrc(text: &str) -> HashMap<String, String> {
    let mut cfg = HashMap::new();
    for line in text.split('\n') {
        let line = line.trim_matches(go_space);
        if line.is_empty() || matches!(line.as_bytes()[0], b';' | b'#' | b'[') {
            continue;
        }
        let (key, val) = match line.split_once('=') {
            Some((k, v)) => (k, v),
            None => (line, "true"),
        };
        let key = key.trim_matches(go_space).replace('_', "-");
        let mut val = val.trim_matches(go_space);
        if let Some(i) = val.find([';', '#'])
            && i > 0
            && matches!(val.as_bytes()[i - 1], b' ' | b'\t')
        {
            val = val[..i].trim_matches(go_space);
        }
        cfg.insert(key, val.trim_matches(['"', '\'']).to_string());
    }
    cfg
}

/// A JSON value which keeps the order and the duplicates of the names of an object, so that a value is decoded the
/// way Go's encoding/json decodes it into a struct: the fields are assigned in the order of the document, and a name
/// matches a field case-insensitively.
#[derive(Debug, Clone, PartialEq)]
pub enum Json {
    Null,
    Bool(bool),
    Number,
    String(String),
    Array,
    Object(Vec<(String, Json)>),
}

impl<'de> Deserialize<'de> for Json {
    fn deserialize<D: Deserializer<'de>>(d: D) -> Result<Json, D::Error> {
        struct V;
        impl<'de> Visitor<'de> for V {
            type Value = Json;
            fn expecting(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
                f.write_str("a JSON value")
            }
            fn visit_unit<E>(self) -> Result<Json, E> {
                Ok(Json::Null)
            }
            fn visit_bool<E>(self, v: bool) -> Result<Json, E> {
                Ok(Json::Bool(v))
            }
            fn visit_i64<E>(self, _: i64) -> Result<Json, E> {
                Ok(Json::Number)
            }
            fn visit_u64<E>(self, _: u64) -> Result<Json, E> {
                Ok(Json::Number)
            }
            fn visit_f64<E>(self, _: f64) -> Result<Json, E> {
                Ok(Json::Number)
            }
            fn visit_str<E>(self, v: &str) -> Result<Json, E> {
                Ok(Json::String(v.to_string()))
            }
            fn visit_string<E>(self, v: String) -> Result<Json, E> {
                Ok(Json::String(v))
            }
            fn visit_seq<A: SeqAccess<'de>>(self, mut a: A) -> Result<Json, A::Error> {
                while a.next_element::<Json>()?.is_some() {}
                Ok(Json::Array)
            }
            fn visit_map<A: MapAccess<'de>>(self, mut a: A) -> Result<Json, A::Error> {
                let mut v = Vec::new();
                while let Some((k, x)) = a.next_entry::<String, Json>()? {
                    v.push((k, x));
                }
                Ok(Json::Object(v))
            }
        }
        d.deserialize_any(V)
    }
}

/// Parses a JSON document. serde_json is stricter than Go in a few corners which do not occur in real package.json
/// files (escapes of lone surrogates, nesting deeper than 128 levels).
fn parse_json(text: &str) -> Option<Json> {
    serde_json::from_str(text).ok()
}

/// `packageJSON`: the part of package.json that the rules look at. The raw fields are `None` when package.json does
/// not have them (`len(raw) == 0` in Go); a `null` is `Some(Json::Null)`.
#[derive(Debug, Clone, Default)]
pub struct PackageJson {
    pub package_manager: String,
    pub trusted_dependencies: Option<Json>,
    pub allow_scripts: Option<Json>,
    /// The namespaces of package.json that aube reads its settings from (`aube.allowBuilds`, `pnpm.allowBuilds`).
    pub aube: Option<Json>,
    pub pnpm: Option<Json>,
}

impl PackageJson {
    /// `json.Unmarshal` into the struct, and when that fails on the type of a field (a "packageManager" that is not a
    /// string), into a map of raw values, which is not worth a decision but keeps the other fields.
    fn parse(text: &str) -> Option<PackageJson> {
        let doc = parse_json(text)?;
        let mut p = PackageJson::default();
        let entries = match &doc {
            Json::Null => return Some(p),
            Json::Object(e) => e,
            _ => return None, // neither the struct nor the map takes it
        };
        // the names match the fields exactly or case-insensitively, the last one winning
        let mut type_error = false;
        for (k, v) in entries {
            let field = |name: &str| k == name || go_equal_fold(k, name);
            if field("packageManager") {
                match v {
                    Json::String(s) => p.package_manager = s.clone(),
                    Json::Null => {}
                    _ => type_error = true,
                }
            } else if field("trustedDependencies") {
                p.trusted_dependencies = Some(v.clone());
            } else if field("allowScripts") {
                p.allow_scripts = Some(v.clone());
            } else if field("aube") {
                p.aube = Some(v.clone());
            } else if field("pnpm") {
                p.pnpm = Some(v.clone());
            }
        }
        if type_error {
            // map[string]json.RawMessage: the exact names, the last one winning
            let raw = |name: &str| entries.iter().rev().find(|(k, _)| k == name).map(|(_, v)| v.clone());
            p.trusted_dependencies = raw("trustedDependencies");
            p.allow_scripts = raw("allowScripts");
            p.aube = raw("aube");
            p.pnpm = raw("pnpm");
            if let Some(Json::String(s)) = raw("packageManager") {
                p.package_manager = s;
            }
        }
        Some(p)
    }

    /// `allowsEveryBuild`: the `allowBuilds` of package.json, in the namespace of aube or of pnpm, has the entry
    /// `"*": true`, which lets every dependency run its build scripts.
    pub fn allows_every_build(&self) -> bool {
        for ns in [&self.aube, &self.pnpm] {
            let Some(ns) = ns else { continue };
            // json.Unmarshal into struct{ AllowBuilds map[string]any }: a value of another type is an error, and
            // several names of the field merge into one map
            let entries = match ns {
                Json::Null => continue,
                Json::Object(e) => e,
                _ => continue,
            };
            let mut builds: Option<HashMap<&str, &Json>> = None;
            let mut ok = true;
            for (k, v) in entries {
                if !(k == "allowBuilds" || go_equal_fold(k, "allowBuilds")) {
                    continue;
                }
                match v {
                    Json::Null => builds = None,
                    Json::Object(m) => {
                        let b = builds.get_or_insert_with(HashMap::new);
                        for (name, x) in m {
                            b.insert(name, x);
                        }
                    }
                    _ => ok = false,
                }
            }
            if ok && builds.is_some_and(|b| b.get("*") == Some(&&Json::Bool(true))) {
                return true;
            }
        }
        false
    }

    /// `managerVersion`: the major and minor version of the package manager that package.json asks for with
    /// `"packageManager": "yarn@4.14.0+sha224.abc"`. `None` when it names no version of that manager.
    pub fn manager_version(&self, manager: &str) -> Option<(i64, i64)> {
        let pm = self.package_manager.strip_prefix('^').unwrap_or(&self.package_manager);
        let (name, ver) = pm.split_once('@')?;
        if name != manager {
            return None;
        }
        static YARN_VERSION_RE: LazyLock<Regex> = LazyLock::new(|| Regex::new(r"^([0-9]+)\.([0-9]+)").unwrap());
        let m = YARN_VERSION_RE.captures(ver)?;
        Some((atoi_safe(&m[1]), atoi_safe(&m[2])))
    }
}

/// `atoiSafe`: the number of the leading digits, which stops growing past about a million.
fn atoi_safe(s: &str) -> i64 {
    let mut n: i64 = 0;
    for c in s.bytes() {
        if !c.is_ascii_digit() || n > 1 << 20 {
            break;
        }
        n = n * 10 + i64::from(c - b'0');
    }
    n
}

/// `filepath.Clean` on Unix.
pub fn go_clean(p: &str) -> String {
    if p.is_empty() {
        return ".".to_string();
    }
    let rooted = p.starts_with('/');
    let mut out: Vec<&str> = Vec::new();
    for part in p.split('/') {
        match part {
            "" | "." => {}
            ".." => {
                if out.last().is_some_and(|l| *l != "..") {
                    out.pop();
                } else if !rooted {
                    out.push("..");
                }
            }
            _ => out.push(part),
        }
    }
    let s = out.join("/");
    if rooted {
        format!("/{s}")
    } else if s.is_empty() {
        ".".to_string()
    } else {
        s
    }
}

/// `filepath.Join` of two elements on Unix.
pub fn go_join(a: &str, b: &str) -> String {
    match (a.is_empty(), b.is_empty()) {
        (true, true) => String::new(),
        (true, false) => go_clean(b),
        (false, true) => go_clean(a),
        (false, false) => go_clean(&format!("{a}/{b}")),
    }
}

/// `filepath.IsAbs`, with the rules of the platform.
pub fn go_is_abs(p: &str) -> bool {
    jactionlint_config::gopath::is_abs(p)
}

/// `filepath.IsLocal`: the path is relative, not empty, and does not leave its directory, with the rules of the
/// platform (on Windows `..\x`, `\x` and `C:x` are not local).
pub fn go_is_local(p: &str) -> bool {
    jactionlint_config::gopath::is_local(p)
}

/// `runContext.commandDirs`: the directories whose configuration files apply to the command: the root of the
/// repository and the working directory of the step (`wd`: its own, else that of the job, else that of the workflow),
/// and the directory chosen with `--prefix` or `--cwd` when it is a literal path inside the repository. `None` when
/// the directory is not known: a working directory or prefix that is an expression, or a `cd` before the command.
pub fn command_dirs(root: &str, wd: Option<&Str>, s: &Script, cmd: &Command) -> Option<Vec<String>> {
    if s.commands.iter().any(|o| o.loc.offset < cmd.loc.offset && (o.name == "cd" || o.name == "pushd")) {
        return None;
    }
    if root.is_empty() {
        // a workflow linted on its own: there are no files to look at, and what they would say is not known
        return Some(Vec::new());
    }
    let mut dirs = vec![root.to_string()];
    let mut add = |v: &str, dyn_: bool| {
        let d = v.trim_matches(go_space);
        if dyn_ || go_is_abs(d) || !go_is_local(d) {
            return false;
        }
        if d != "." && !d.is_empty() {
            dirs.push(go_join(root, d));
        }
        true
    };
    if let Some(wd) = wd
        && !add(&wd.value, wd.contains_expression())
    {
        return None;
    }
    for w in cmd.flag_values(&["--prefix", "--cwd", "-C", "--dir"]) {
        if !add(&w.value, w.dynamic()) {
            return None;
        }
    }
    Some(dirs)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn npmrc() {
        let c = parse_npmrc("; comment\n# x\n[section]\nignore_scripts = \"true\"\nfoo\nbar=1 ; note\nbaz=a;b\n");
        assert_eq!(c.get("ignore-scripts").map(String::as_str), Some("true"));
        assert_eq!(c.get("foo").map(String::as_str), Some("true"));
        assert_eq!(c.get("bar").map(String::as_str), Some("1"));
        assert_eq!(c.get("baz").map(String::as_str), Some("a;b"));
        assert_eq!(c.len(), 4);
    }

    #[test]
    fn package_json() {
        let p = PackageJson::parse(r#"{"packageManager": "yarn@4.14.0+sha224.abc"}"#).unwrap();
        assert_eq!(p.manager_version("yarn"), Some((4, 14)));
        assert_eq!(p.manager_version("pnpm"), None);
        let p = PackageJson::parse(r#"{"PackageManager": "^pnpm@11.0.0"}"#).unwrap();
        assert_eq!(p.manager_version("pnpm"), Some((11, 0)));
        // a field of another type keeps the others
        let p = PackageJson::parse(r#"{"packageManager": 5, "trustedDependencies": null}"#).unwrap();
        assert_eq!(p.package_manager, "");
        assert_eq!(p.trusted_dependencies, Some(Json::Null));
        assert!(PackageJson::parse("{").is_none());
        assert!(PackageJson::parse("[]").is_none());
        assert!(PackageJson::parse("null").is_some());
        let p = PackageJson::parse(r#"{"aube": {"allowBuilds": {"*": true}}}"#).unwrap();
        assert!(p.allows_every_build());
        let p = PackageJson::parse(r#"{"pnpm": {"allowBuilds": {"*": false}}, "aube": 1}"#).unwrap();
        assert!(!p.allows_every_build());
    }

    #[test]
    fn paths() {
        assert_eq!(go_join("/r", "web/../x/"), "/r/x");
        assert_eq!(go_join("r", "."), "r");
        assert!(go_is_local("web"));
        assert!(go_is_local("."));
        assert!(!go_is_local("../web"));
        assert!(!go_is_local("a/../../b"));
        assert!(!go_is_local(""));
        assert!(!go_is_local("/a"));
        // on Windows `\` separates, so `..\web` leaves the repository there
        assert_eq!(go_is_local(r"..\web"), !cfg!(windows));
        assert_eq!(go_is_local(r"C:\web"), !cfg!(windows));
    }
}
