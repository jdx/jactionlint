//! install.go: the commands which install packages or run them without installing.

use std::collections::HashSet;
use std::sync::{Arc, LazyLock};

use regex::Regex;

use super::command::set;
use super::{Command, Word};

/// A package from the default registry (PyPI, npm, crates.io, rubygems, apt, Homebrew).
pub const KIND_REGISTRY: &str = "registry";
/// A Go module path.
pub const KIND_MODULE: &str = "module";
/// A git repository (`git+https://...@ref`, `github:o/r#ref`, `--git`).
pub const KIND_GIT: &str = "git";
/// A download URL.
pub const KIND_URL: &str = "url";
/// A local path or archive.
pub const KIND_PATH: &str = "path";
/// A word which is entirely an expression, variable or substitution: nothing is known.
pub const KIND_DYNAMIC: &str = "dynamic";

/// A command which installs packages or runs them without installing (`npx`).
///
/// Pinning is judged from the command line only. "Pinned" means an exact version (or a commit/tag for git sources,
/// a digest for URLs) is named. Ranges (`>=1`, `^1`, `~=1.2`), tags (`latest`) and nothing at all are not pinned. A
/// version which is a variable or an expression (`pkg==$V`, `pkg@${{ matrix.v }}`) counts as pinned: the author
/// chose a version explicitly, and flagging it would be noise.
#[derive(Clone, Debug, Default)]
pub struct Install {
    /// The command, an index of [`Script::commands`](super::Script::commands).
    pub cmd: usize,
    /// The tool of the command ([`Command::tool`]). `uv pip install` is tool "uv".
    pub tool: String,
    /// "pypi", "npm", "crates", "go", "rubygems", "apt" or "brew".
    pub ecosystem: &'static str,
    /// The subcommand: install, add, ci, get, binstall, run, dlx, exec, ...
    pub verb: String,
    /// Whether the packages are only run, not installed (npx, pnpm dlx, pipx run, uvx, ...).
    pub run: bool,
    /// Whether the installation is explicitly global (`-g`, `--global`, `yarn global`).
    pub global: bool,
    /// The packages named on the command line.
    pub packages: Vec<Package>,
    /// The requirement files (`pip install -r requirements.txt`). Their content is unknown.
    pub requirements: Vec<Arc<Word>>,
    /// Whether the installation is bound to a lock file or hashes: `npm ci`, `--frozen-lockfile`, `--immutable`,
    /// `--locked`, `--frozen`, `--require-hashes`, `uv sync`.
    pub locked: bool,
    /// Whether the command, as written, does not run the lifecycle scripts of the packages it installs:
    /// `--ignore-scripts` (also `--ignore-scripts=true`), Yarn's `--mode=skip-build`, or an npm command that only
    /// writes the lock file (`--package-lock-only`, `--dry-run`). Only set for npm, pnpm, yarn, bun and aube.
    pub no_scripts: bool,
    /// Whether no package is named: the project's manifest and lock file decide (`npm install`, `pip install -r
    /// file`, `uv sync`).
    pub from_manifest: bool,
}

/// One package argument of an install.
#[derive(Clone, Debug)]
pub struct Package {
    /// The argument. For packages named by a flag (`--version`, `--from`) it is the word of the name.
    pub word: Arc<Word>,
    /// The argument as given, `requests==2.0` or `left-pad@1.3.0`.
    pub spec: String,
    /// The package name without version, empty for dynamic arguments.
    pub name: String,
    /// The version or requirement part, empty if there is none.
    pub version: String,
    /// One of the `KIND_` constants.
    pub kind: &'static str,
    /// Whether an exact version is named, see [`Install`].
    pub pinned: bool,
    /// Whether the argument contains an expression, variable or substitution.
    pub dynamic: bool,
    /// Whether the package is a path on disk.
    pub local: bool,
}

impl Package {
    fn new(word: &Arc<Word>, kind: &'static str) -> Self {
        Package {
            word: word.clone(),
            spec: String::new(),
            name: String::new(),
            version: String::new(),
            kind,
            pinned: false,
            dynamic: false,
            local: false,
        }
    }
}

fn re(s: &str) -> Regex {
    Regex::new(s).unwrap()
}

static RE_EXACT_NPM: LazyLock<Regex> =
    LazyLock::new(|| re(r"^=?v?[0-9]+\.[0-9]+\.[0-9]+(-[0-9A-Za-z.-]+)?(\+[0-9A-Za-z.-]+)?$"));
static RE_EXACT_CARGO: LazyLock<Regex> =
    LazyLock::new(|| re(r"^=?[0-9]+\.[0-9]+\.[0-9]+(-[0-9A-Za-z.-]+)?(\+[0-9A-Za-z.-]+)?$"));
static RE_EXACT_GEM: LazyLock<Regex> = LazyLock::new(|| re(r"^(=[\t\n\x0C\r ]*)?[0-9]+(\.[0-9A-Za-z]+)*$"));
static RE_HEX: LazyLock<Regex> = LazyLock::new(|| re(r"^[0-9a-fA-F]{7,64}$"));
// A version tag has at least a minor version. "v1" is a moving major tag, and "2024-release" or "v1-nightly" are
// names, not versions.
static RE_TAG_LIKE: LazyLock<Regex> =
    LazyLock::new(|| re(r"^v?[0-9]+(\.[0-9]+)+(-[0-9A-Za-z.-]+)?(\+[0-9A-Za-z.-]+)?$"));
static RE_PY_NAME: LazyLock<Regex> =
    LazyLock::new(|| re(r"^([A-Za-z0-9][A-Za-z0-9._-]*)(\[[^\]]*\])?[\t\n\x0C\r ]*(.*)$"));
static RE_DIGEST: LazyLock<Regex> = LazyLock::new(|| re(r"(sha256|sha384|sha512)[=:]|@sha256:"));

/// installOf classifies the command, None if it is not an install.
pub(super) fn install_of(c: &Command) -> Option<Install> {
    if c.tool.is_empty() || c.name_word.is_none() {
        return None;
    }
    let mut inst = Install { cmd: c.index, tool: c.tool.clone(), ..Default::default() };
    let ok = match c.tool.as_str() {
        "pip" => inst.pip(c, &c.positional),
        "uv" => inst.uv(c),
        "uvx" => {
            (inst.ecosystem, inst.run, inst.verb) = ("pypi", true, "run".to_string());
            inst.run_target(c, &c.positional, &["--from"], pypi_package);
            true
        }
        "pipx" => inst.pipx(c),
        "npm" | "pnpm" | "yarn" | "bun" | "aube" => inst.node(c),
        "npx" | "bunx" | "pnpm-dlx" | "aubx" => {
            (inst.ecosystem, inst.run, inst.verb) = ("npm", true, "run".to_string());
            inst.run_target(c, &c.positional, &["--package", "-p"], npm_package);
            true
        }
        "cargo" => inst.cargo(c),
        "go" => inst.golang(c),
        "gem" => inst.gem(c),
        "apt" => inst.apt(c),
        "brew" => inst.brew(c),
        _ => false,
    };
    if !ok {
        return None;
    }
    if inst.packages.is_empty() && inst.requirements.is_empty() && !inst.run {
        inst.from_manifest = true;
    }
    Some(inst)
}

type Parse = fn(&Arc<Word>) -> Package;

fn dynamic_package(w: &Arc<Word>) -> Package {
    let mut p = Package::new(w, KIND_DYNAMIC);
    p.spec = w.value.clone();
    p.dynamic = true;
    p
}

/// entirelyDynamic returns whether the word starts with an expansion: its package name is not known.
fn entirely_dynamic(w: &Word) -> bool {
    w.proc_subst || w.value.starts_with('$') || w.value.starts_with('`')
}

/// versionIsDynamic returns whether the version comes from an expression or variable.
fn version_is_dynamic(v: &str) -> bool {
    v.contains("${{") || v.contains('$')
}

fn is_local_path(v: &str) -> bool {
    v == "."
        || v == ".."
        || v.starts_with("./")
        || v.starts_with("../")
        || v.starts_with('/')
        || v.starts_with('~')
        || v.starts_with(".\\")
        || v.starts_with("..\\")
}

/// refPinned: a git ref which names a commit or a version tag.
pub(super) fn ref_pinned(r: &str) -> bool {
    RE_HEX.is_match(r) || RE_TAG_LIKE.is_match(r) || version_is_dynamic(r)
}

fn finish(mut p: Package, w: &Arc<Word>) -> Package {
    p.word = w.clone();
    p.spec = w.value.clone();
    p.dynamic = w.dynamic();
    if p.kind == KIND_PATH {
        p.local = true;
    }
    p
}

/// The text before the first `sep`: `strings.SplitN(s, sep, 2)[0]`.
fn before<'a>(s: &'a str, sep: &str) -> &'a str {
    s.find(sep).map_or(s, |i| &s[..i])
}

/// pypiPackage parses a requirement specifier (PEP 508 subset).
fn pypi_package(w: &Arc<Word>) -> Package {
    if entirely_dynamic(w) {
        return dynamic_package(w);
    }
    let mut v = w.value.trim();
    if let Some(i) = v.find(';') {
        v = v[..i].trim();
    }
    let mut p = Package::new(w, KIND_REGISTRY);
    if is_local_path(v) || (w.glob && v.contains('/')) || (!v.contains("://") && !v.contains(" @ ") && archive_ext(v)) {
        p.kind = KIND_PATH;
        p.name = v.to_string();
    } else if v.contains("://") || v.starts_with("git+") || v.contains(" @ ") {
        let (name, url) = match v.find(" @ ") {
            Some(i) => (v[..i].trim(), v[i + 3..].trim()),
            None => ("", v),
        };
        p.name = name.to_string();
        p.version = url.to_string();
        p.kind = KIND_URL;
        if url.starts_with("git+") || before(url, "#").ends_with(".git") || before(url, "@").contains("git+") {
            p.kind = KIND_GIT;
            p.pinned = url_ref_pinned(url);
        } else {
            p.pinned = RE_DIGEST.is_match(url);
        }
    } else {
        match RE_PY_NAME.captures(v) {
            None => {
                p.kind = KIND_DYNAMIC;
                p.name = v.to_string();
            }
            Some(m) => {
                p.name = m[1].to_string();
                p.version = m[3].trim().to_string();
                if let Some(i) = p.version.find("==") {
                    let rest = &p.version[i + 2..];
                    p.pinned = !rest.trim().ends_with('*'); // == 1.* is a range
                }
                if p.name.starts_with('$') {
                    p.kind = KIND_DYNAMIC;
                }
            }
        }
    }
    finish(p, w)
}

fn archive_ext(v: &str) -> bool {
    [".whl", ".tar.gz", ".tgz", ".zip", ".tar.bz2", ".tar.xz", ".tar"].iter().any(|e| v.ends_with(e))
}

/// urlRefPinned: `scheme://host/path@ref#fragment`. Only a ref after the host counts.
fn url_ref_pinned(url: &str) -> bool {
    let mut url = before(url, "#");
    if let Some(i) = url.find("://") {
        url = &url[i + 3..];
    }
    // strip user@ before the host
    let Some(slash) = url.find('/') else {
        return false;
    };
    let path = &url[slash..];
    path.rfind('@').is_some_and(|at| ref_pinned(&path[at + 1..]))
}

/// npmPackage parses an npm/yarn/pnpm/bun package argument.
fn npm_package(w: &Arc<Word>) -> Package {
    if entirely_dynamic(w) {
        return dynamic_package(w);
    }
    let v = w.value.as_str();
    let mut p = Package::new(w, KIND_REGISTRY);
    if is_local_path(v)
        || w.glob
        || v.starts_with("file:")
        || v.starts_with("link:")
        || v.starts_with("workspace:")
        || (!v.contains("://") && archive_ext(v) && !v.starts_with('@'))
    {
        p.kind = KIND_PATH;
        p.name = v.to_string();
    } else if v.starts_with("git+")
        || v.starts_with("git://")
        || v.starts_with("github:")
        || v.starts_with("gitlab:")
        || v.starts_with("bitbucket:")
        || v.starts_with("gist:")
        || v.starts_with("ssh://")
        || is_github_shorthand(v)
    {
        p.kind = KIND_GIT;
        p.name = v.to_string();
        if let Some(i) = v.rfind('#') {
            p.name = v[..i].to_string();
            p.version = v[i + 1..].to_string();
            let r = p.version.strip_prefix("semver:").unwrap_or(&p.version);
            p.pinned =
                ref_pinned(r) && !r.contains(['^', '~', '*', '<', '>', '|', 'x', 'X', ' ']) || RE_HEX.is_match(r);
        }
    } else if v.contains("://") {
        p.kind = KIND_URL;
        p.name = v.to_string();
        p.pinned = RE_DIGEST.is_match(v);
    } else {
        // `jsr:@std/path@1.0.0` (pnpm, yarn 4, bun, aube) and `npm:left-pad@1.3.0` name a registry package
        let mut name = v.strip_prefix("jsr:").unwrap_or(v);
        name = name.strip_prefix("npm:").unwrap_or(name);
        let mut ver = "";
        if let Some(i) = name.rfind('@').filter(|&i| i > 0) {
            (name, ver) = (&name[..i], &name[i + 1..]);
        }
        p.name = name.to_string();
        p.version = ver.to_string();
        p.pinned = !ver.is_empty() && (RE_EXACT_NPM.is_match(ver) || version_is_dynamic(ver));
        if ver.starts_with("npm:") {
            // alias: name@npm:other@1.2.3
            if let Some(i) = ver.rfind('@').filter(|&i| i > 4) {
                p.pinned = RE_EXACT_NPM.is_match(&ver[i + 1..]);
            }
        }
    }
    finish(p, w)
}

/// isGithubShorthand reports `owner/repo` and `owner/repo#ref` (npm treats them as GitHub repositories).
fn is_github_shorthand(v: &str) -> bool {
    if v.starts_with('@') || v.starts_with('.') || v.starts_with('/') {
        return false;
    }
    let base = before(v, "#");
    base.matches('/').count() == 1 && !base.contains('@') && !base.contains(':')
}

static NODE_INSTALL_VERBS: LazyLock<HashSet<&str>> =
    LazyLock::new(|| set("install i add in ins inst insta instal isnt isnta isntal isntall a"));
static NODE_CI_VERBS: LazyLock<HashSet<&str>> =
    LazyLock::new(|| set("ci clean-install cit clean-install-test install-ci-test"));
// The commands of aube (the usage spec of aube 2.7). `install` takes no package: `aube add` does. `ci` is a frozen
// install that deletes node_modules first. `exec` (alias `x`) only runs a binary that is installed; it never fetches
// one, unlike `npm exec`: the commands that fetch a tool are `dlx` and `aubx`. `recursive` (`multi`, `m`) runs another
// command in every package of the workspace, like `-r`.
static AUBE_INSTALL_VERBS: LazyLock<HashSet<&str>> = LazyLock::new(|| set("install i install-test it"));
static AUBE_ADD_VERBS: LazyLock<HashSet<&str>> = LazyLock::new(|| set("add a"));
static AUBE_CI_VERBS: LazyLock<HashSet<&str>> = LazyLock::new(|| set("ci clean-install ic install-clean"));
pub(super) static AUBE_RECURSIVE_VERBS: LazyLock<HashSet<&str>> = LazyLock::new(|| set("recursive multi m"));

/// goMetaPackages are the package patterns of the go command that name no module to fetch: `tool` (Go 1.24) is the
/// tools of the tool directives of go.mod, `all` the packages of the main module and its dependencies, and `std` and
/// `cmd` the standard library and the go commands. go.mod and go.sum, or the toolchain, fix their versions for `go
/// install`; `go get` with them upgrades go.mod, as `go get tool` updates the tools, so it stays unpinned.
const GO_META_PACKAGES: [&str; 4] = ["tool", "all", "std", "cmd"];

/// reGoExactVersion matches a version of a Go module which names one release: vMAJOR.MINOR.PATCH with an optional
/// prerelease and build part, which includes the pseudo-versions (v0.0.0-20240101120000-0123456789ab). Queries such
/// as v1, v1.2, latest, upgrade, patch or a branch name resolve to whatever matches at the time.
static RE_GO_EXACT_VERSION: LazyLock<Regex> =
    LazyLock::new(|| re(r"^v[0-9]+\.[0-9]+\.[0-9]+(?:-[0-9A-Za-z.-]+)?(?:\+[0-9A-Za-z.-]+)?$"));

impl Install {
    fn add(&mut self, w: &Arc<Word>, parse: Parse) {
        self.packages.push(parse(w));
    }

    fn add_all(&mut self, ws: &[Arc<Word>], parse: Parse) {
        for w in ws {
            self.add(w, parse);
        }
    }

    /// runTarget handles `npx pkg args...`: the package is the first positional, or the values of the package flags.
    fn run_target(&mut self, c: &Command, pos: &[Arc<Word>], names: &[&str], parse: Parse) {
        let vs = c.flag_values(names);
        if !vs.is_empty() {
            self.add_all(&vs, parse);
            return;
        }
        if let Some(first) = pos.first() {
            self.add(first, parse);
        }
    }

    /// pip implements `pip install` for the positional words starting at pos[0] being the verb.
    fn pip(&mut self, c: &Command, pos: &[Arc<Word>]) -> bool {
        self.ecosystem = "pypi";
        if pos.is_empty() || pos[0].dynamic() || pos[0].value != "install" {
            return false;
        }
        self.verb = "install".to_string();
        self.add_all(&pos[1..], pypi_package);
        self.add_all(&c.flag_values(&["-e", "--editable"]), pypi_package);
        self.requirements.extend(c.flag_values(&["-r", "--requirement"]));
        self.locked = c.has_flag(&["--require-hashes"]);
        true
    }

    fn uv(&mut self, c: &Command) -> bool {
        self.ecosystem = "pypi";
        let pos = &c.positional;
        if pos.is_empty() || pos[0].dynamic() {
            return false;
        }
        match pos[0].value.as_str() {
            "pip" => {
                if pos.len() < 2 || pos[1].dynamic() {
                    return false;
                }
                match pos[1].value.as_str() {
                    "install" => {
                        self.locked = c.has_flag(&["--require-hashes"]);
                        self.verb = "install".to_string();
                        self.add_all(&pos[2..], pypi_package);
                        self.add_all(&c.flag_values(&["-e", "--editable"]), pypi_package);
                        self.requirements.extend(c.flag_values(&["-r", "--requirement"]));
                        true
                    }
                    "sync" => {
                        // `uv pip sync reqs.txt` installs exactly the listed requirement files, not the project lock
                        // file
                        self.verb = "sync".to_string();
                        self.locked = true;
                        self.requirements.extend(pos[2..].iter().cloned());
                        true
                    }
                    _ => false,
                }
            }
            "tool" => {
                if pos.len() < 2 || pos[1].dynamic() {
                    return false;
                }
                match pos[1].value.as_str() {
                    "install" => {
                        self.verb = "install".to_string();
                        self.packages_from_or(c, &pos[2..], pypi_package);
                        true
                    }
                    "run" => {
                        self.verb = "run".to_string();
                        self.run = true;
                        self.run_target(c, &pos[2..], &["--from"], pypi_package);
                        true
                    }
                    _ => false,
                }
            }
            "add" => {
                self.verb = "add".to_string();
                self.add_all(&pos[1..], pypi_package);
                self.requirements.extend(c.flag_values(&["-r", "--requirements"]));
                true
            }
            "sync" => {
                self.verb = "sync".to_string();
                self.locked = true;
                true
            }
            _ => false,
        }
    }

    /// fromOr: `--from SPEC` names the package of a tool, the positional is then the executable.
    fn packages_from_or(&mut self, c: &Command, pos: &[Arc<Word>], parse: Parse) {
        let vs = c.flag_values(&["--from"]);
        if !vs.is_empty() {
            self.add_all(&vs, parse);
            return;
        }
        self.add_all(pos, parse);
    }

    fn pipx(&mut self, c: &Command) -> bool {
        self.ecosystem = "pypi";
        let pos = &c.positional;
        if pos.is_empty() || pos[0].dynamic() {
            return false;
        }
        match pos[0].value.as_str() {
            "install" => {
                self.verb = "install".to_string();
                self.packages_from_or(c, &pos[1..], pypi_package);
                let vs = c.flag_values(&["--spec"]);
                if !vs.is_empty() {
                    self.packages.clear();
                    self.add_all(&vs, pypi_package);
                }
                true
            }
            "run" => {
                self.verb = "run".to_string();
                self.run = true;
                let vs = c.flag_values(&["--spec"]);
                if !vs.is_empty() {
                    self.add_all(&vs, pypi_package);
                } else if pos.len() > 1 {
                    self.add(&pos[1], pypi_package);
                }
                true
            }
            "inject" => {
                self.verb = "inject".to_string();
                if pos.len() > 2 {
                    self.add_all(&pos[2..], pypi_package);
                }
                true
            }
            _ => false,
        }
    }

    /// node handles npm, pnpm, yarn, bun and aube.
    fn node(&mut self, c: &Command) -> bool {
        self.ecosystem = "npm";
        let mut pos = c.positional.as_slice();
        let mut global = c.has_flag(&["-g", "--global"])
            || c.flag(&["--location"]).and_then(|f| f.value.as_ref()).is_some_and(|v| v.value == "global");
        if c.tool == "yarn" && !pos.is_empty() && !pos[0].dynamic() && pos[0].value == "global" {
            global = true;
            pos = &pos[1..];
        }
        self.global = global;
        self.locked = freezes_lockfile(c);
        self.no_scripts = skips_scripts(c);
        if pos.is_empty() {
            if c.tool == "yarn" {
                // `yarn` installs
                self.verb = "install".to_string();
                return true;
            }
            return false;
        }
        if pos[0].dynamic() {
            return false;
        }
        if c.tool == "aube" {
            return self.aube(c, pos);
        }
        let verb = pos[0].value.as_str();
        let tool = c.tool.as_str();
        if (verb == "dlx" && (tool == "pnpm" || tool == "yarn"))
            || (verb == "x" && tool == "bun")
            || ((verb == "exec" || verb == "x") && tool == "npm")
        {
            self.verb = verb.to_string();
            self.run = true;
            self.run_target(c, &pos[1..], &["--package", "-p"], npm_package);
            return true;
        }
        if NODE_CI_VERBS.contains(verb) {
            self.verb = "ci".to_string();
            self.locked = true;
            return true;
        }
        if NODE_INSTALL_VERBS.contains(verb) {
            self.verb = verb.to_string();
            if verb == "a" && tool != "bun" {
                return false;
            }
            if matches!(tool, "bun" | "pnpm" | "yarn" | "npm") {
                self.add_all(&pos[1..], npm_package);
            }
            return true;
        }
        false
    }

    /// aube handles `aube`, whose positional words start with the command (and `aube recursive` with another
    /// command). pos is not empty and its first word is not dynamic.
    fn aube(&mut self, c: &Command, mut pos: &[Arc<Word>]) -> bool {
        if AUBE_RECURSIVE_VERBS.contains(pos[0].value.as_str()) && pos.len() > 1 && !pos[1].dynamic() {
            pos = &pos[1..];
        }
        let verb = pos[0].value.as_str();
        if verb == "dlx" {
            self.verb = verb.to_string();
            self.run = true;
            self.run_target(c, &pos[1..], &["--package", "-p"], npm_package);
            return true;
        }
        if AUBE_CI_VERBS.contains(verb) {
            self.verb = "ci".to_string();
            self.locked = true;
            return true;
        }
        if AUBE_INSTALL_VERBS.contains(verb) {
            self.verb = "install".to_string();
            return true;
        }
        if AUBE_ADD_VERBS.contains(verb) {
            self.verb = "add".to_string();
            self.add_all(&pos[1..], npm_package);
            return true;
        }
        false
    }

    fn cargo(&mut self, c: &Command) -> bool {
        self.ecosystem = "crates";
        let pos = &c.positional;
        if pos.is_empty() || pos[0].dynamic() || (pos[0].value != "install" && pos[0].value != "binstall") {
            return false;
        }
        self.verb = pos[0].value.clone();
        self.locked = c.has_flag(&["--locked", "--frozen"]);
        let version = c.flag_values(&["--version", "--vers"]).last().map(|v| v.value.clone()).unwrap_or_default();
        let mut git_pinned = false;
        let git = c.has_flag(&["--git"]);
        if git {
            for w in c.flag_values(&["--rev", "--tag"]) {
                git_pinned = git_pinned || ref_pinned(&w.value);
            }
        }
        for w in &pos[1..] {
            if entirely_dynamic(w) {
                self.packages.push(dynamic_package(w));
                continue;
            }
            let mut p = Package::new(w, KIND_REGISTRY);
            p.name = w.value.clone();
            match w.value.find('@').filter(|&i| i > 0) {
                Some(i) => {
                    p.name = w.value[..i].to_string();
                    p.version = w.value[i + 1..].to_string();
                }
                None => p.version = version.clone(),
            }
            p.pinned = !p.version.is_empty() && (RE_EXACT_CARGO.is_match(&p.version) || version_is_dynamic(&p.version));
            if git {
                p.kind = KIND_GIT;
                p.pinned = p.pinned || git_pinned;
            }
            self.packages.push(finish(p, w));
        }
        for w in c.flag_values(&["--path"]) {
            let mut p = Package::new(&w, KIND_PATH);
            p.name = w.value.clone();
            self.packages.push(finish(p, &w));
        }
        if pos.len() == 1 && !c.has_flag(&["--path"]) {
            let gits = c.flag_values(&["--git"]);
            if let Some(g) = gits.first() {
                let mut p = Package::new(g, KIND_GIT);
                p.name = g.value.clone();
                p.pinned = git_pinned;
                self.packages.push(finish(p, g));
            }
        }
        true
    }

    fn golang(&mut self, c: &Command) -> bool {
        self.ecosystem = "go";
        let pos = &c.positional;
        if pos.is_empty() || pos[0].dynamic() || (pos[0].value != "install" && pos[0].value != "get") {
            return false;
        }
        self.verb = pos[0].value.clone();
        for w in &pos[1..] {
            if entirely_dynamic(w) {
                self.packages.push(dynamic_package(w));
                continue;
            }
            let mut p = Package::new(w, KIND_MODULE);
            p.name = w.value.clone();
            if let Some(i) = w.value.rfind('@').filter(|&i| i > 0) {
                p.name = w.value[..i].to_string();
                p.version = w.value[i + 1..].to_string();
                p.pinned = RE_GO_EXACT_VERSION.is_match(&p.version)
                    || RE_HEX.is_match(&p.version)
                    || version_is_dynamic(&p.version);
            } else if self.verb == "install" && GO_META_PACKAGES.contains(&w.value.as_str()) && !w.dynamic() {
                p.pinned = true;
            }
            if is_local_path(&w.value) || w.glob {
                p.kind = KIND_PATH;
            }
            self.packages.push(finish(p, w));
        }
        true
    }

    fn gem(&mut self, c: &Command) -> bool {
        self.ecosystem = "rubygems";
        let pos = &c.positional;
        if pos.is_empty() || pos[0].dynamic() || pos[0].value != "install" {
            return false;
        }
        self.verb = "install".to_string();
        let version = c.flag_values(&["-v", "--version"]).last().map(|v| v.value.clone()).unwrap_or_default();
        for w in &pos[1..] {
            if entirely_dynamic(w) {
                self.packages.push(dynamic_package(w));
                continue;
            }
            let mut p = Package::new(w, KIND_REGISTRY);
            p.name = w.value.clone();
            p.version = version.clone();
            if let Some(i) = w.value.find(':').filter(|&i| i > 0) {
                p.name = w.value[..i].to_string();
                p.version = w.value[i + 1..].to_string();
            }
            if is_local_path(&w.value) || w.value.ends_with(".gem") {
                p.kind = KIND_PATH;
            }
            p.pinned =
                !p.version.is_empty() && (RE_EXACT_GEM.is_match(p.version.trim()) || version_is_dynamic(&p.version));
            self.packages.push(finish(p, w));
        }
        true
    }

    fn apt(&mut self, c: &Command) -> bool {
        self.ecosystem = "apt";
        let pos = &c.positional;
        if pos.is_empty() || pos[0].dynamic() || (pos[0].value != "install" && pos[0].value != "reinstall") {
            return false;
        }
        self.verb = pos[0].value.clone();
        for w in &pos[1..] {
            if entirely_dynamic(w) {
                self.packages.push(dynamic_package(w));
                continue;
            }
            let mut p = Package::new(w, KIND_REGISTRY);
            p.name = w.value.clone();
            if is_local_path(&w.value) || w.value.ends_with(".deb") {
                p.kind = KIND_PATH;
            } else {
                if let Some(i) = w.value.find('=').filter(|&i| i > 0) {
                    p.name = w.value[..i].to_string();
                    p.version = w.value[i + 1..].to_string();
                    p.pinned = !p.version.is_empty() && !p.version.contains('*');
                }
                if let Some(i) = p.name.find('/').filter(|&i| i > 0) {
                    // pkg/release
                    p.name.truncate(i);
                }
            }
            self.packages.push(finish(p, w));
        }
        true
    }

    fn brew(&mut self, c: &Command) -> bool {
        self.ecosystem = "brew";
        let pos = &c.positional;
        if pos.is_empty() || pos[0].dynamic() || (pos[0].value != "install" && pos[0].value != "reinstall") {
            return false;
        }
        self.verb = pos[0].value.clone();
        for w in &pos[1..] {
            if entirely_dynamic(w) {
                self.packages.push(dynamic_package(w));
                continue;
            }
            let mut p = Package::new(w, KIND_REGISTRY);
            p.name = w.value.clone();
            if is_local_path(&w.value) || w.value.ends_with(".rb") {
                p.kind = KIND_PATH;
            } else if w.value.contains("://") {
                p.kind = KIND_URL;
            } else if let Some(i) = w.value.rfind('@').filter(|&i| i > 0) {
                // versioned formulae (`python@3.12`) are the closest thing to a pin Homebrew has
                p.name = w.value[..i].to_string();
                p.version = w.value[i + 1..].to_string();
                p.pinned = true;
            }
            self.packages.push(finish(p, w));
        }
        true
    }
}

/// aubeVerb returns the command of an aube command line: the first positional word, or the one after `recursive`
/// (`multi`, `m`), which runs another command in every package of the workspace like `-r` does. "" if there is none
/// or it is dynamic.
pub(super) fn aube_verb(c: &Command) -> &str {
    let v = c.verb();
    if AUBE_RECURSIVE_VERBS.contains(v) && !c.sub(1).is_empty() {
        return c.sub(1);
    }
    v
}

/// freezesLockfile reports whether an npm, pnpm, yarn or bun command is bound to the lock file: `--frozen-lockfile`,
/// `--immutable` or `--ci`, none of which counts when it is given the value false (`--frozen-lockfile=false` turns
/// the freeze off) or when `--no-frozen-lockfile` comes with it.
fn freezes_lockfile(c: &Command) -> bool {
    if c.has_flag(&["--no-frozen-lockfile"]) {
        return false;
    }
    c.flags.iter().any(|f| {
        matches!(f.name.as_str(), "--frozen-lockfile" | "--immutable" | "--ci")
            && f.value.as_ref().is_none_or(|v| v.dynamic() || !is_false_word(&v.value))
    })
}

/// skipsScripts reports whether the flags of an npm, pnpm, yarn or bun command keep it from running lifecycle
/// scripts. The last of `--ignore-scripts` and `--no-ignore-scripts` wins, `--ignore-scripts=false` is the same as
/// the second. A value that is not known (`--ignore-scripts=$X`) counts as set: the author made the choice.
fn skips_scripts(c: &Command) -> bool {
    let mut ignore = false;
    for f in &c.flags {
        match f.name.as_str() {
            "--ignore-scripts" => {
                ignore = f.value.as_ref().is_none_or(|v| v.dynamic() || !is_false_word(&v.value));
            }
            "--no-ignore-scripts" => ignore = false,
            "--mode" => {
                // Yarn 2+: `--mode=skip-build` skips the build scripts of the dependencies
                if f.value.as_ref().is_some_and(|v| v.value == "skip-build") {
                    return true;
                }
            }
            _ => {}
        }
    }
    if ignore {
        return true;
    }
    c.tool == "npm" && c.has_flag(&["--package-lock-only", "--lockfile-only", "--dry-run"])
}

fn is_false_word(v: &str) -> bool {
    matches!(jactionlint_core::gofmt::go_to_lower(v.trim()).as_str(), "false" | "0" | "no" | "off")
}
