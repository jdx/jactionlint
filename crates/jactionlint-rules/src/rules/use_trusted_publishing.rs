//! The port of rule_use_trusted_publishing.go: packaging workflows that publish with a long-lived credential
//! although the registry supports trusted publishing, an OIDC based tokenless authentication.
//!
//! It reports `run:` steps with a publish command (`twine upload`, `uv publish`, `cargo publish`, `npm publish`,
//! `gem push`, `dotnet nuget push`, ...) in a job that cannot request an OIDC token (`id-token: write`), and the
//! steps of the well known publishing actions that are given a password or token. Publishing to another registry
//! than the public one, and dry runs, are not reported. The pedantic findings are in the module `pedantic`.

mod pedantic;

use jactionlint_config::gopath;
use jactionlint_core::gofmt::{go_equal_fold, go_quote, go_to_lower};
use jactionlint_shell::runscript::{Command, Script, Word};
use jactionlint_workflow::ast::{Exec, ExecAction, ExecRun, Job, Pos, Step, Str, Workflow, contains_expression};
use jactionlint_workflow::uses::{UsesKind, UsesRef};

use super::github_env::rule_enabled;
use super::taint::{GoRe, StepCursor, go_regex, quote, trim_space};
use crate::pass::{Pass, VisitResult};
use crate::rule::{ActionScope, Rule, RuleBase, RuleFactory};
use crate::support::helpers::SECRET_REF_RE;
use crate::support::posture::action_input;
use crate::support::run_context::{RunContext, script_origin};

/// `RuleUseTrustedPublishing`.
pub struct RuleUseTrustedPublishing {
    base: RuleBase,
    ctx: RunContext,
    cursor: StepCursor,
    /// The root of the repository, `None` when unknown.
    root: Option<String>,
    /// The `defaults.run.working-directory` of the workflow.
    wf_working_directory: Option<Str>,
}

impl RuleUseTrustedPublishing {
    pub fn new() -> RuleUseTrustedPublishing {
        RuleUseTrustedPublishing {
            base: RuleBase::new(
                "use-trusted-publishing",
                "Checks for publishing with long-lived credentials instead of trusted publishing",
            ),
            ctx: RunContext::default(),
            cursor: StepCursor::default(),
            root: None,
            wf_working_directory: None,
        }
    }
}

impl Default for RuleUseTrustedPublishing {
    fn default() -> RuleUseTrustedPublishing {
        RuleUseTrustedPublishing::new()
    }
}

/// `trustedPublishing`: how an ecosystem is published to without a long-lived credential: the registry and what to
/// use instead.
fn trusted_publishing(eco: &str) -> (&'static str, &'static str) {
    match eco {
        "pypi" => {
            ("PyPI", r#"trusted publishing with pypa/gh-action-pypi-publish and the permission "id-token: write""#)
        }
        "rubygems" => {
            ("RubyGems", r#"trusted publishing with rubygems/release-gem and the permission "id-token: write""#)
        }
        "crates" => (
            "crates.io",
            r#"trusted publishing with rust-lang/crates-io-auth-action and the permission "id-token: write""#,
        ),
        "npm" => (
            "npm",
            r#"trusted publishing: configure the trusted publisher of the package on npmjs.com and grant the permission "id-token: write", then no token is needed"#,
        ),
        "nuget" => ("NuGet", r#"trusted publishing with NuGet/login and the permission "id-token: write""#),
        _ => ("", ""),
    }
}

/// `publishCredentialVars`: the environment variables that carry the long-lived credential of a registry.
fn publish_credential_vars(eco: &str) -> &'static [&'static str] {
    match eco {
        "pypi" => &[
            "TWINE_PASSWORD",
            "UV_PUBLISH_TOKEN",
            "UV_PUBLISH_PASSWORD",
            "POETRY_PYPI_TOKEN_PYPI",
            "POETRY_HTTP_BASIC_PYPI_PASSWORD",
            "HATCH_INDEX_AUTH",
            "FLIT_PASSWORD",
            "MATURIN_PYPI_TOKEN",
            "PDM_PUBLISH_PASSWORD",
        ],
        "rubygems" => &["GEM_HOST_API_KEY", "RUBYGEMS_API_KEY"],
        "crates" => &["CARGO_REGISTRY_TOKEN"],
        "npm" => &["NODE_AUTH_TOKEN", "NPM_TOKEN", "NPM_CONFIG_TOKEN", "YARN_NPM_AUTH_TOKEN"],
        "nuget" => &["NUGET_API_KEY"],
        _ => &[],
    }
}

/// `publicRegistries`: the values of the registry options that mean the public registry, which is the one that
/// supports trusted publishing.
const PUBLIC_REGISTRIES: &[&str] = &[
    "pypi",
    "testpypi",
    "https://upload.pypi.org/legacy/",
    "https://test.pypi.org/legacy/",
    "https://registry.npmjs.org",
    "https://registry.npmjs.org/",
    "https://rubygems.org",
    "https://rubygems.org/",
    "nuget.org",
    "https://api.nuget.org/v3/index.json",
    "crates-io",
    "https://crates.io",
    "https://crates.io/",
    "https://github.com/rust-lang/crates.io-index",
    "sparse+https://index.crates.io/",
    "https://index.crates.io/",
];

/// `npmRegistrySettings`: the keys of the configuration of npm, pnpm, aube and yarn that choose the registry.
const NPM_REGISTRY_SETTINGS: &[&str] = &["registry", "npmregistryserver", "npmpublishregistry"];

/// `oidcExchangeActions`: the actions that trade the OIDC token of the job for a short-lived registry token.
const OIDC_EXCHANGE_ACTIONS: &[&str] = &["rust-lang/crates-io-auth-action", "nuget/login"];

/// `envRegistryRegex`: a registry that is the whole value of a variable of the `env` context.
static ENV_REGISTRY_REGEX: GoRe = GoRe::new(|| go_regex(r"^\$\{\{\s*env\.([A-Za-z_][A-Za-z0-9_]*)\s*\}\}$"));
static STEP_OUTPUT_RE: GoRe = GoRe::new(|| go_regex(r"(?i)\bsteps\.([a-z_][a-z0-9_-]*)\.outputs\."));

/// What the checks of a publish need to know of the run: the context, the job (`rule.job`), the root of the
/// repository and the working directory of the workflow.
struct Scope<'a> {
    ctx: &'a RunContext,
    job: Option<&'a Job>,
    root: Option<&'a str>,
    wf_working_directory: Option<&'a Str>,
}

impl Scope<'_> {
    /// `credentialFlag`: the name of the option of the publish command that carries a long-lived credential, or "".
    /// `-p` is the password of twine, and the package of cargo, so it counts for PyPI only. An option whose value is
    /// the token of an exchange of the OIDC token is not one.
    fn credential_flag(&self, c: &Command, eco: &str) -> String {
        for f in &c.flags {
            if let Some(v) = &f.value
                && ["--token", "--password", "--api-key", "-p"].contains(&f.name.as_str())
                && c.tool != "gh"
                && (f.name != "-p" || eco == "pypi")
                && !self.exchanged_token(&v.exprs)
            {
                return f.name.clone();
            }
        }
        String::new()
    }

    /// `npmRegistryIsPrivate`: the publish goes to a registry other than the public one although the command does
    /// not say so. The registry of the publish is decided in the order npm decides it, and the LAST word wins: the
    /// `--registry` of the command, the environment, then the files written in the order the job runs. A value that
    /// is an expression or otherwise unknown is a private registry.
    fn npm_registry_is_private(&self, step: &Step, s: &Script, publish: &Command) -> bool {
        for f in &publish.flags {
            if f.name == "--registry"
                && let Some(v) = &f.value
            {
                return !registry_value_is_public(&self.registry_from_env(step, &v.value));
            }
        }
        let mut env_public = false;
        for name in ["npm_config_registry", "YARN_NPM_REGISTRY_SERVER", "YARN_NPM_PUBLISH_REGISTRY"] {
            for env in [step.env.as_ref(), self.ctx.job_env(), self.ctx.workflow_env()] {
                let Some(env) = env else { continue };
                let mut found = false;
                for (key, v) in env.vars.iter().flatten() {
                    if go_equal_fold(key, name) {
                        found = true;
                        if !registry_value_is_public(&v.value.value) {
                            return true;
                        }
                    }
                }
                if found {
                    // the nearest scope that sets it decides, and it is public here: a file cannot override the
                    // environment of the process
                    env_public = env_public || registry_env_applies_to(name, &publish.tool);
                    break;
                }
            }
        }
        if env_public {
            return false;
        }
        let mut private = false;
        let mut scoped: Vec<(String, bool)> = Vec::new(); // scope -> its registry is private; set by `@scope:registry`
        if let Some(job) = self.job {
            for st in job.steps.iter().flatten() {
                if std::ptr::eq(st, step) {
                    break;
                }
                let Some(Exec::Action(e)) = &st.exec else { continue };
                let Some(u) = &e.uses else { continue };
                if u.contains_expression() || UsesRef::parse(&u.value).canonical_name() != "actions/setup-node" {
                    continue;
                }
                if let Some(r) = action_input(e, "registry-url")
                    && !r.is_empty()
                {
                    private = !registry_value_is_public(&self.registry_from_env(st, r));
                }
            }
        }
        for c in &s.commands {
            if c.loc.offset >= publish.loc.offset {
                break;
            }
            if !matches!(c.tool.as_str(), "npm" | "yarn" | "pnpm" | "aube") || c.positional.len() < 3 {
                continue;
            }
            let verb = if c.sub(0) == "config" && c.sub(1) == "set" {
                2
            } else if c.sub(0) == "set" {
                1
            } else {
                continue;
            };
            let (key, val) = (&c.positional[verb], &c.positional[verb + 1..]);
            if val.is_empty() {
                continue;
            }
            let mut k = go_to_lower(&key.value);
            let mut scope = String::new();
            if let Some(i) = k.rfind(':') {
                if k.starts_with('@') {
                    scope = k[..i].to_string(); // @scope:registry
                }
                k = k[i + 1..].to_string();
            }
            if key.dynamic() || !NPM_REGISTRY_SETTINGS.contains(&k.as_str()) {
                continue;
            }
            let now = !registry_value_is_public(&val[0].value);
            if !scope.is_empty() {
                // the registry of one scope: it decides only for the packages of the scope
                let old = scoped.iter().find(|(s, _)| *s == scope).is_some_and(|(_, p)| *p);
                let v = (c.cond && old) || now;
                match scoped.iter_mut().find(|(s, _)| *s == scope) {
                    Some(e) => e.1 = v,
                    None => scoped.push((scope, v)),
                }
            } else if c.cond {
                private = private || now;
            } else {
                private = now;
            }
        }
        if private {
            return true;
        }
        if !scoped.iter().any(|(_, p)| *p) {
            return false;
        }
        // A private registry for a scope hides the publish only when the package is of that scope. The name is read
        // from package.json: when it cannot be read with confidence the publish stays unreported.
        let Some(name) = self.published_package_name(step, s, publish) else { return true };
        scoped.iter().any(|(scope, p)| *p && name.starts_with(&format!("{scope}/")))
    }

    /// `publishedPackageName`: the lower case name of the package that the npm, pnpm or yarn publish uploads, read
    /// from the package.json of the directory it runs in. `None` when that cannot be known.
    fn published_package_name(&self, step: &Step, s: &Script, publish: &Command) -> Option<String> {
        let (root, job) = (self.root?, self.job?);
        if root.is_empty() {
            return None;
        }
        for f in &publish.flags {
            if matches!(
                f.name.as_str(),
                "-w" | "--workspace"
                    | "--workspaces"
                    | "--prefix"
                    | "-C"
                    | "--cwd"
                    | "--dir"
                    | "--filter"
                    | "-F"
                    | "-r"
                    | "--recursive"
            ) {
                return None;
            }
        }
        if s.commands.iter().any(|c| c.loc.offset < publish.loc.offset && (c.name == "cd" || c.name == "pushd")) {
            return None;
        }
        for st in job.steps.iter().flatten() {
            if let Some(Exec::Run(r)) = &st.exec
                && let Some(run) = &r.run
                && manifest_touched(&run.value)
            {
                return None;
            }
            if std::ptr::eq(st, step) {
                break;
            }
        }
        let mut wd = self.wf_working_directory;
        if let Some(w) = job.defaults.as_ref().and_then(|d| d.run.as_ref()).and_then(|r| r.working_directory.as_ref()) {
            wd = Some(w);
        }
        if let Some(Exec::Run(run)) = &step.exec
            && let Some(w) = &run.working_directory
        {
            wd = Some(w);
        }
        let mut dir = root.to_string();
        if let Some(wd) = wd {
            if wd.contains_expression() {
                return None;
            }
            let d = trim_space(&wd.value);
            if !d.is_empty() && d != "." {
                if !is_local(d) {
                    return None;
                }
                dir = join(&dir, d);
            }
        }
        // `npm publish DIR`; `yarn npm publish` takes no folder
        let first = if publish.tool == "yarn" && publish.sub(0) == "npm" { 2 } else { 1 };
        if publish.positional.len() > first {
            let arg = &publish.positional[first];
            let v = &arg.value;
            if arg.dynamic() || v.contains([':', '@']) || v.ends_with(".tgz") || v.ends_with(".tar.gz") || !is_local(v)
            {
                return None;
            }
            dir = join(&dir, v);
        }
        let b = std::fs::read(join(&dir, "package.json")).ok()?;
        let name = package_name(&b)?;
        let name = trim_space(&name);
        if name.is_empty() {
            return None;
        }
        Some(go_to_lower(name))
    }

    /// `registryFromEnv`: the registry that an expression of the form `${{ env.NAME }}` stands for, when the
    /// workflow sets NAME for the step to a value that is written out. Any other value is returned as it is.
    fn registry_from_env(&self, step: &Step, v: &str) -> String {
        let t = trim_space(trim_space(v).trim_matches(['"', '\'']));
        let Some(m) = ENV_REGISTRY_REGEX.captures(t) else { return v.to_string() };
        if let Some(val) = self.ctx.env_value(step, &m[1])
            && !val.contains_expression()
        {
            return val.value.clone();
        }
        v.to_string()
    }

    /// `credentialVar`: the name of the variable of the step that holds a long-lived credential for the registry of
    /// the ecosystem, or "". A variable that is set to nothing, and a variable that is set from the output of an
    /// action that exchanges the OIDC token for a short-lived one, is not one.
    fn credential_var(&self, step: &Step, eco: &str) -> String {
        for &name in publish_credential_vars(eco) {
            let Some(v) = self.ctx.env_value(step, name) else { continue };
            if trim_space(&v.value).is_empty() || is_empty_expression(&v.value) {
                continue;
            }
            let exprs = expressions_of(&v.value);
            if !exprs.is_empty() && self.exchanged_token(&exprs) {
                continue;
            }
            return name.to_string();
        }
        String::new()
    }

    /// `exchangedToken`: the expressions read the output of a step of the job that runs an action of
    /// [`OIDC_EXCHANGE_ACTIONS`].
    fn exchanged_token<S: AsRef<str>>(&self, exprs: &[S]) -> bool {
        let Some(job) = self.job else { return false };
        for expr in exprs {
            let expr = expr.as_ref();
            if SECRET_REF_RE.is_match(expr) {
                continue; // `secrets.TOKEN || steps.auth.outputs.token` publishes with the secret whenever it is set
            }
            for m in STEP_OUTPUT_RE.captures_iter(expr) {
                for st in job.steps.iter().flatten() {
                    let Some(id) = &st.id else { continue };
                    if !go_equal_fold(&id.value, &m[1]) {
                        continue;
                    }
                    if let Some(Exec::Action(a)) = &st.exec
                        && let Some(u) = &a.uses
                        && OIDC_EXCHANGE_ACTIONS.contains(&UsesRef::parse(&u.value).canonical_name().as_str())
                    {
                        return true;
                    }
                }
            }
        }
        false
    }
}

/// `filepath.IsLocal` on Unix: the path is relative and stays below the directory it is evaluated in.
fn is_local(p: &str) -> bool {
    if p.is_empty() || p.starts_with('/') {
        return false;
    }
    let p = if p.split('/').any(|part| part == "." || part == "..") { gopath::clean(p) } else { p.to_string() };
    !(p == ".." || p.starts_with("../"))
}

/// `filepath.Join` of two paths that are not empty.
fn join(a: &str, b: &str) -> String {
    gopath::clean(&format!("{a}/{b}"))
}

/// The `name` of a package.json, as `json.Unmarshal` into a struct with a field `Name string \`json:"name"\`` reads
/// it: every key that matches "name" without regard to case sets it in the order of the file, a null leaves it as it
/// is, and any other value than a string is an error, as is a document that is not an object or null. Invalid UTF-8
/// in a string and a `\u` escape of a lone surrogate become U+FFFD, as in Go. `None` on an error.
fn package_name(b: &[u8]) -> Option<String> {
    struct Name(String);
    impl<'de> serde::Deserialize<'de> for Name {
        fn deserialize<D: serde::Deserializer<'de>>(d: D) -> Result<Name, D::Error> {
            struct V;
            impl<'de> serde::de::Visitor<'de> for V {
                type Value = Name;
                fn expecting(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
                    f.write_str("an object or null")
                }
                fn visit_unit<E: serde::de::Error>(self) -> Result<Name, E> {
                    Ok(Name(String::new()))
                }
                fn visit_map<A: serde::de::MapAccess<'de>>(self, mut m: A) -> Result<Name, A::Error> {
                    let mut name = String::new();
                    let mut bad = false;
                    while let Some(k) = m.next_key::<String>()? {
                        let v: serde_json::Value = m.next_value()?;
                        if !go_equal_fold(&k, "name") {
                            continue;
                        }
                        match v {
                            serde_json::Value::String(s) => name = s,
                            serde_json::Value::Null => {}
                            // Go records the error and decodes the rest of the document
                            _ => bad = true,
                        }
                    }
                    if bad {
                        return Err(serde::de::Error::custom("name is not a string"));
                    }
                    Ok(Name(name))
                }
            }
            d.deserialize_any(V)
        }
    }
    serde_json::from_str::<Name>(&go_surrogates(&String::from_utf8_lossy(b))).ok().map(|n| n.0)
}

/// The JSON text with every `\u` escape of a surrogate that is not the first half of a pair followed by the second
/// replaced by `\ufffd`, as Go's `unquote` decodes it, where serde_json rejects the document.
fn go_surrogates(s: &str) -> std::borrow::Cow<'_, str> {
    let b = s.as_bytes();
    let hex4 = |i: usize| {
        let h = b.get(i..i + 4)?;
        if !h.iter().all(u8::is_ascii_hexdigit) {
            return None;
        }
        u32::from_str_radix(std::str::from_utf8(h).ok()?, 16).ok()
    };
    let (mut out, mut last, mut i) = (String::new(), 0, 0);
    while i < b.len() {
        if b[i] != b'\\' {
            i += 1;
            continue;
        }
        // an escape of another character, `\\` among them, is skipped whole
        let Some(r) = hex4(i + 2).filter(|_| b.get(i + 1) == Some(&b'u')) else {
            i += 2;
            continue;
        };
        if !(0xd800..0xe000).contains(&r) {
            i += 6;
            continue;
        }
        let low = (b.get(i + 6..i + 8) == Some(b"\\u")).then(|| hex4(i + 8)).flatten();
        if r < 0xdc00 && low.is_some_and(|l| (0xdc00..0xe000).contains(&l)) {
            i += 12;
            continue;
        }
        out.push_str(&s[last..i]);
        out.push_str("\\ufffd");
        i += 6;
        last = i;
    }
    if last == 0 {
        return std::borrow::Cow::Borrowed(s);
    }
    out.push_str(&s[last..]);
    std::borrow::Cow::Owned(out)
}

/// `manifestTouched`: the script text may rewrite package.json.
fn manifest_touched(t: &str) -> bool {
    if t.contains("pkg set") || t.contains("pkg delete") || t.contains("pkg fix") {
        return true;
    }
    if !t.contains("package.json") {
        return false;
    }
    [">", "sed ", "jq ", "tee ", "mv ", "cp ", "node ", "python"].iter().any(|w| t.contains(w))
}

/// `registryEnvAppliesTo`: the environment variable chooses the registry of the tool: `npm_config_*` is read by
/// npm, pnpm, aube and yarn 1, `YARN_*` by yarn.
fn registry_env_applies_to(name: &str, tool: &str) -> bool {
    if name.starts_with("YARN_") {
        return tool == "yarn";
    }
    matches!(tool, "npm" | "pnpm" | "yarn" | "aube")
}

/// `registryValueIsPublic`: the value is the public registry of npm or empty. An expression is not.
fn registry_value_is_public(v: &str) -> bool {
    let v = trim_space(trim_space(v).trim_matches(['"', '\'']));
    v.is_empty() || PUBLIC_REGISTRIES.contains(&v)
}

/// `expressionsOf`: the inner texts of the ${{ }} expressions in the string.
fn expressions_of(s: &str) -> Vec<String> {
    let mut out = Vec::new();
    let mut s = s;
    loop {
        let Some(i) = s.find("${{") else { return out };
        let Some(j) = s[i..].find("}}") else { return out };
        out.push(s.get(i + 3..i + j).unwrap_or_default().to_string());
        s = &s[i + j + 2..];
    }
}

/// `isEmptyExpression`: the string is an expression of an empty string literal.
fn is_empty_expression(s: &str) -> bool {
    let e = expressions_of(s);
    e.len() == 1
        && trim_space(&trim_space(s).replacen(&format!("${{{{{}}}}}", e[0]), "", 1)).is_empty()
        && (trim_space(&e[0]) == "''" || trim_space(&e[0]) == "\"\"")
}

/// `trustedPublishingMessage`.
fn trusted_publishing_message(cmd: &str, registry: &str, instead: &str, cred: &str, granted: bool) -> String {
    let mut msg = format!("{} publishes to {registry}", quote(cmd));
    if !cred.is_empty() {
        msg += &format!(" with the long-lived credential {cred}");
    }
    if granted {
        msg += ", although the job can request an OIDC token (\"id-token: write\")";
    }
    format!("{msg}. prefer {instead}")
}

/// `powerShellPublishes`: the commands of the publish tools as they are written in a PowerShell script.
static POWER_SHELL_PUBLISHES: std::sync::LazyLock<Vec<(&'static str, &'static str, regex::Regex)>> =
    std::sync::LazyLock::new(|| {
        [
            ("crates", "cargo publish", r"(?i)\bcargo\s+publish\b"),
            ("npm", "npm publish", r"(?i)\b(?:npm|pnpm|bun|aube)\s+publish\b"),
            ("npm", "yarn npm publish", r"(?i)\byarn\s+npm\s+publish\b"),
            ("pypi", "twine upload", r"(?i)\btwine\s+upload\b"),
            ("pypi", "uv publish", r"(?i)\buv\s+publish\b"),
            ("pypi", "poetry publish", r"(?i)\b(?:poetry|flit|hatch|pdm)\s+publish\b"),
            ("rubygems", "gem push", r"(?i)\bgem\s+push\b"),
            ("nuget", "dotnet nuget push", r"(?i)\bdotnet\s+nuget\s+push\b"),
            ("nuget", "nuget push", r"(?i)\bnuget(?:\.exe)?\s+push\b"),
        ]
        .into_iter()
        .map(|(eco, cmd, re)| (eco, cmd, go_regex(re)))
        .collect()
    });

static POWER_SHELL_NO_PUBLISH_RE: GoRe = GoRe::new(|| {
    go_regex(
        r"(?i)(--dry-run|-dryrun|-whatif|--registry|--index-url|--repository-url|--repository\b|-source\b|--source\b|\s-r\s)",
    )
});
static POWER_SHELL_TOKEN_RE: GoRe = GoRe::new(|| go_regex(r"(?i)\s(--token|--password|--api-key|-apikey|-k)[\s=]"));

/// The lines of a PowerShell script without their `\r`, as `strings.Split(strings.ReplaceAll(v, "\r\n", "\n"),
/// "\n")` gives them.
fn power_shell_lines(v: &str) -> Vec<String> {
    v.replace("\r\n", "\n").split('\n').map(str::to_string).collect()
}

/// `checkPowerShell`: the publish commands of a PowerShell script. The default shell of the Windows runners is
/// pwsh, so the packages that are built on them are published from such a script (zizmor#1848).
fn check_power_shell(base: &mut RuleBase, sc: &Scope<'_>, step: &Step, run: &ExecRun, granted: bool) {
    let Some(r) = &run.run else { return };
    let origin = script_origin(r, None);
    for (i, line) in power_shell_lines(&r.value).iter().enumerate() {
        let code = match line.find('#') {
            Some(j) => &line[..j],
            None => line.as_str(),
        };
        if trim_space(code).is_empty() || POWER_SHELL_NO_PUBLISH_RE.is_match(code) {
            continue;
        }
        for (eco, cmd, re) in POWER_SHELL_PUBLISHES.iter() {
            let Some(loc) = re.find(code) else { continue };
            let mut cred = sc.credential_var(step, eco);
            if cred.is_empty()
                && let Some(m) = POWER_SHELL_TOKEN_RE.captures(code)
                && !sc.exchanged_token(&expressions_of(code))
            {
                cred = go_to_lower(&m[1]);
            }
            if granted && cred.is_empty() {
                break;
            }
            let (registry, instead) = trusted_publishing(eco);
            let pos = origin.map(i + 1, code[..loc.start()].chars().count() + 1);
            base.error_id_at(
                "use-trusted-publishing",
                Pos::new(pos.line, pos.col),
                trusted_publishing_message(cmd, registry, instead, &cred, granted),
            );
            break;
        }
    }
}

/// `publishCommand`: the command publishes a package to a public registry that supports trusted publishing. It
/// returns the ecosystem and the command as written in messages. resolve turns the value of a registry that is a
/// variable of the workflow into what the workflow sets it to.
fn publish_command(c: &Command, resolve: &dyn Fn(&str) -> String) -> Option<(&'static str, String)> {
    if let Some(p) = c.publishes() {
        if p.kind != "package" || p.dry_run {
            return None;
        }
        let eco = match p.tool.as_str() {
            "twine" | "uv" | "poetry" | "flit" | "hatch" => "pypi",
            "cargo" => "crates",
            "npm" | "pnpm" | "bun" | "yarn" | "aube" => "npm",
            "gem" => "rubygems",
            _ => return None,
        };
        if let Some(r) = &p.registry
            && !registry_is_public(r, resolve)
        {
            return None;
        }
        return Some((eco, trim_space(&format!("{} {}", p.tool, p.verb)).to_string()));
    }
    // Forms the analyzer does not know as publishes. A dry run and a registry of your own are skipped like they
    // are for the commands it knows. The analyzer does not know the options of these tools, so the words are read
    // here.
    if c.has_flag(&["--dry-run"]) || fallback_registry_is_private(c) {
        return None;
    }
    let pos = |i: usize| c.sub(i);
    let has = |words: &[&str]| words.iter().all(|w| c.positional.iter().any(|p| p.value == *w));
    let name = c.name.as_str();
    if name == "pdm" && pos(0) == "publish" {
        return Some(("pypi", "pdm publish".to_string()));
    }
    if go_equal_fold(name, "nuget") || go_equal_fold(name, "nuget.exe") {
        if pos(0) == "push" {
            return Some(("nuget", "nuget push".to_string()));
        }
        return None;
    }
    if (go_equal_fold(name, "dotnet") || go_equal_fold(name, "dotnet.exe")) && pos(0) == "nuget" && pos(1) == "push" {
        return Some(("nuget", "dotnet nuget push".to_string()));
    }
    if name == "bundle" && pos(0) == "exec" && pos(1) == "gem" && pos(2) == "push" {
        return Some(("rubygems", "bundle exec gem push".to_string()));
    }
    if c.tool == "uvx" && !c.positional.is_empty() && c.positional[0].value.starts_with("twine") && has(&["upload"]) {
        return Some(("pypi", "uvx twine upload".to_string()));
    }
    if c.tool == "uv" && pos(0) == "run" && has(&["twine", "upload"]) {
        return Some(("pypi", "uv run twine upload".to_string()));
    }
    if c.tool == "uv" && pos(0) == "tool" && pos(1) == "run" && has(&["twine", "upload"]) {
        return Some(("pypi", "uv tool run twine upload".to_string()));
    }
    if name == "cargo" && (pos(0) == "mono" || pos(0) == "workspaces") && pos(1) == "publish" {
        return Some(("crates", format!("cargo {} publish", pos(0))));
    }
    if c.tool == "pipx"
        && pos(0) == "run"
        && c.positional.len() > 1
        && c.positional[1].value.starts_with("twine")
        && has(&["upload"])
    {
        return Some(("pypi", "pipx run twine upload".to_string()));
    }
    None
}

/// `fallbackRegistryIsPrivate`: a command selects a registry other than the public one with -r, --repository,
/// --repository-url, -s, --source or -Source, either as the next word or after "=".
fn fallback_registry_is_private(c: &Command) -> bool {
    let names = ["-r", "--repository", "--repository-url", "-s", "--source", "-source"];
    for (i, a) in c.args.iter().enumerate() {
        let (name, value) = match a.value.split_once('=') {
            Some((n, v)) => (n, Some(v)),
            None => (a.value.as_str(), None),
        };
        if !names.contains(&go_to_lower(name).as_str()) || (a.dynamic() && value.is_none()) {
            continue;
        }
        let value = match value {
            Some(v) => v,
            None => {
                if i + 1 >= c.args.len() {
                    continue;
                }
                let next = &c.args[i + 1];
                if next.dynamic() {
                    return true;
                }
                next.value.as_str()
            }
        };
        if !PUBLIC_REGISTRIES.contains(&value) {
            return true;
        }
    }
    false
}

fn registry_is_public(w: &Word, resolve: &dyn Fn(&str) -> String) -> bool {
    let mut v = w.value.clone();
    if w.dynamic() {
        // a variable of the workflow with a value that is written out is not dynamic
        v = resolve(&w.value);
        if v == w.value || contains_expression(&v) {
            return false;
        }
    }
    PUBLIC_REGISTRIES.contains(&trim_space(&v))
}

/// `defaultOrPublicRepository`.
fn default_or_public_repository(e: &ExecAction, names: &[&str]) -> bool {
    names.iter().all(|n| action_input(e, n).is_none_or(|v| PUBLIC_REGISTRIES.contains(&v)))
}

/// The `manual` of `trustedPublishingActions`: whether the step of a publishing action uses a manually configured
/// credential, with the input to point at and what the step does.
fn manual_credential(action: &str, e: &ExecAction) -> Option<(&'static str, &'static str)> {
    let input = |n: &str| action_input(e, n);
    match action {
        "pypa/gh-action-pypi-publish" => {
            if input("password").is_none_or(str::is_empty)
                || !default_or_public_repository(e, &["repository-url", "repository_url"])
            {
                return None;
            }
            Some(("password", "is given a password"))
        }
        "rubygems/configure-rubygems-credentials" => {
            if input("api-token").is_none_or(str::is_empty) {
                return None;
            }
            if let Some(g) = input("gem-server")
                && g != "https://rubygems.org"
                && g != "https://rubygems.org/"
            {
                return None;
            }
            Some(("api-token", "is given an API token"))
        }
        "rubygems/release-gem" => {
            if !input("setup-trusted-publisher").is_some_and(|v| go_equal_fold(v, "false")) {
                return None;
            }
            Some(("setup-trusted-publisher", "is told not to set up trusted publishing"))
        }
        "actions/setup-node" => {
            let r = input("registry-url")?;
            if r != "https://registry.npmjs.org" && r != "https://registry.npmjs.org/" {
                return None;
            }
            if !input("always-auth").is_some_and(|v| go_equal_fold(v, "true")) {
                return None;
            }
            Some(("always-auth", "sends a token with every request to npm"))
        }
        _ => None,
    }
}

/// The ecosystem of an action of `trustedPublishingActions`.
fn publishing_action_eco(action: &str) -> Option<&'static str> {
    match action {
        "pypa/gh-action-pypi-publish" => Some("pypi"),
        "rubygems/configure-rubygems-credentials" | "rubygems/release-gem" => Some("rubygems"),
        "actions/setup-node" => Some("npm"),
        _ => None,
    }
}

/// `checkAction`.
fn check_action(base: &mut RuleBase, e: &ExecAction) {
    let Some(uses) = &e.uses else { return };
    if uses.contains_expression() {
        return;
    }
    let u = UsesRef::parse(&uses.value);
    if u.kind != UsesKind::Action {
        return;
    }
    let name = u.canonical_name();
    let Some(eco) = publishing_action_eco(&name) else { return };
    let Some((input, what)) = manual_credential(&name, e) else { return };
    let pos = e.inputs.as_ref().and_then(|i| i.get(input)).map_or(uses.pos, |i| i.value.pos);
    let (registry, instead) = trusted_publishing(eco);
    base.error_id_at(
        "use-trusted-publishing",
        pos,
        format!(
            "action {} publishes to {registry} but {what} (input {}) instead of using trusted publishing. prefer {instead}",
            go_quote(&uses.value),
            go_quote(input)
        ),
    );
}

impl RuleUseTrustedPublishing {
    /// `checkRun`.
    fn check_run(&mut self, n: &Step, run: &ExecRun) {
        if self.ctx.permissions_come_from_caller() {
            return;
        }
        // "id-token: write" is also asked for provenance or to sign in to a cloud provider, so it does not say that
        // the publish uses it. A job that can request the token but passes a long-lived credential to the publish
        // command is still publishing with the credential (zizmor#1848)
        let granted = self.ctx.grants_id_token();
        let sc = Scope {
            ctx: &self.ctx,
            job: self.cursor.job(),
            root: self.root.as_deref(),
            wf_working_directory: self.wf_working_directory.as_ref(),
        };
        let step = self.cursor.step(n);
        let Some(a) = self.ctx.script(Some(run)) else {
            let shell = self.ctx.shell_name(run);
            if run.run.is_some() && (shell == "pwsh" || shell == "powershell") {
                check_power_shell(&mut self.base, &sc, step, run, granted);
            }
            return;
        };
        let s = &a.script;
        for c in &s.commands {
            let Some((eco, cmd)) = publish_command(c, &|v| sc.registry_from_env(step, v)) else { continue };
            if eco == "npm" && sc.npm_registry_is_private(step, s, c) {
                continue;
            }
            let (registry, instead) = trusted_publishing(eco);
            let mut cred = sc.credential_var(step, eco);
            if cred.is_empty() {
                cred = sc.credential_flag(c, eco);
            }
            if granted && cred.is_empty() {
                continue;
            }
            let (start, end) = a.command_range(c);
            let e = self.base.error_id_at(
                "use-trusted-publishing",
                start,
                trusted_publishing_message(&cmd, registry, instead, &cred, granted),
            );
            e.end_line = end.line;
            e.end_column = end.col;
        }
    }
}

impl Pass for RuleUseTrustedPublishing {
    fn visit_workflow_pre(&mut self, n: &Workflow) -> VisitResult {
        self.ctx.enter_workflow(n);
        self.wf_working_directory =
            n.defaults.as_ref().and_then(|d| d.run.as_ref()).and_then(|r| r.working_directory.clone());
        Ok(())
    }

    fn visit_job_pre(&mut self, n: &Job) -> VisitResult {
        self.ctx.enter_job(n);
        self.cursor.enter_job(n);
        Ok(())
    }

    fn visit_job_post(&mut self, n: &Job) -> VisitResult {
        self.check_job_pedantic(n);
        self.ctx.leave_job();
        self.cursor.leave_job();
        Ok(())
    }

    fn visit_step(&mut self, n: &Step) -> VisitResult {
        self.cursor.visit_step();
        match &n.exec {
            Some(Exec::Action(e)) => check_action(&mut self.base, e),
            Some(Exec::Run(e)) => self.check_run(n, e),
            _ => {}
        }
        Ok(())
    }
}

impl Rule for RuleUseTrustedPublishing {
    fn base(&self) -> &RuleBase {
        &self.base
    }
    fn base_mut(&mut self) -> &mut RuleBase {
        &mut self.base
    }
}

/// The factory of the rule, which `rule::PORTED` lists.
pub static FACTORY: RuleFactory = RuleFactory {
    name: "use-trusted-publishing",
    ids: &["use-trusted-publishing"],
    action: ActionScope::Applies,
    action_except: &[],
    new: |env| {
        if !rule_enabled(env, "use-trusted-publishing") {
            return vec![];
        }
        let mut r = RuleUseTrustedPublishing::new();
        r.root = env.project_root.map(str::to_string);
        vec![Box::new(r)]
    },
};

#[cfg(test)]
mod tests;
