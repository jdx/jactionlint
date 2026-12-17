//! `cargo xtask check-checks [-fix] [-quiet] FILE`: keeps the example outputs and the playground links of
//! docs/checks.md in step with the linter. It lints every example input of the page, rewrites the `Output:` block and
//! the `[Playground]` link below it, and fails when the file differs from the result. The port of
//! scripts/check-checks of v2; scripts/check-checks/README.md describes the format of a section.
//!
//! One difference from v2: the zlib stream of a playground link. v2 compresses with Go's compress/zlib, whose bytes no
//! Rust crate writes. A link whose decoded input is the input of its example is kept as it is, whoever wrote it, and
//! only a link of another input is written again, with miniz_oxide. So the links of the page do not change, and a
//! new link opens the same input in the playground.

use std::collections::BTreeMap;
use std::path::{Path, PathBuf};
use std::process::Command;
use std::sync::Arc;
use std::sync::atomic::{AtomicUsize, Ordering};
use std::time::{Duration, SystemTime, UNIX_EPOCH};

use base64::Engine as _;
use base64::engine::general_purpose::STANDARD;
use jactionlint::{ColorOption, Linter, LinterOptions, Output};
use jactionlint_config::registry::Profile;
use jactionlint_yaml::{Kind, Node, Style};

/// `exampleDay`: the day the outputs of the examples of the document are made on, 2026-10-13 in UTC.
fn example_day() -> SystemTime {
    UNIX_EPOCH + Duration::from_secs(20_739 * 86_400)
}

/// The first line of the examples of the online checks. Those checks need the GitHub API, so the example is run with
/// the recorded answers in testdata/online/github.json instead (the same ones the tests of the checks use).
const REQUIRES_ONLINE_MARKER: &str = "# requires --online";

/// A line of the head of the example of a check that runs only when shellcheck does not: the example is run with
/// `--shellcheck=`, whether or not the machine has the command.
const WITHOUT_SHELLCHECK_MARKER: &str = "# without shellcheck";

/// `# select: id[,id]` runs only those rules (the option --select) and `# profile: pedantic` runs the profile (the
/// option --profile).
const SELECT_MARKER: &str = "# select:";
const PROFILE_MARKER: &str = "# profile:";
/// Names the file of the example in the project, `# file: .github/workflows/ci.yml`. The findings name it and the
/// project has it, so a rule that reads the workflows of the repository sees the example too.
const FILE_MARKER: &str = "# file:";
/// Makes the repository of the example a clone of a repository with these branches, `# branches: main, develop`. The
/// first one is the default branch of the remote origin, for a rule that reads the branches of the clone.
const BRANCHES_MARKER: &str = "# branches:";

/// The blocks that follow an example input and come before its output: the configuration to lint with (merged over
/// the example configuration) and a file of the project to lint in.
const EXAMPLE_CONFIG_HEADER: &str = "Example config:";
const EXAMPLE_FILE_HEADER: &str = "Example file: ";

/// The address of the playground in a link.
const PLAYGROUND_URL: &str = "https://jactionlint.jdx.dev/#";

/// The longest line which the bufio.Scanner of v2 reads (`bufio.MaxScanTokenSize`).
const MAX_LINE: usize = 64 * 1024;

/// What the tool needs to lint one example: the input, the kind of file it is, and what it runs with.
struct Example<'a> {
    src: &'a str,
    heading: &'a str,
    /// The YAML of an `Example config:` block, merged over the example configuration, or empty.
    config: &'a str,
    /// The `Example file:` blocks, by the path in the project.
    files: &'a BTreeMap<String, String>,
}

/// The options that the head of an example input sets.
#[derive(Debug, Default, PartialEq)]
struct Markers {
    online: bool,
    no_shell: bool,
    select: Vec<String>,
    profile: String,
    file: String,
    /// The branches of the remote of the repository, the default one first
    branches: Vec<String>,
}

/// `parseMarkers`: reads the marker lines at the head of an example input. The head ends at the first line which is
/// not a marker, so a comment of the example that comes after it stays a comment.
fn parse_markers(src: &str) -> Result<Markers, String> {
    let mut m = Markers::default();
    for l in src.split('\n') {
        if l == REQUIRES_ONLINE_MARKER {
            m.online = true;
        } else if l == WITHOUT_SHELLCHECK_MARKER {
            m.no_shell = true;
        } else if let Some(rest) = l.strip_prefix(SELECT_MARKER) {
            m.select.extend(rest.split(',').map(str::trim).filter(|s| !s.is_empty()).map(String::from));
            if m.select.is_empty() {
                return Err(format!("{} lists no rule ID", go_quote(l)));
            }
        } else if let Some(rest) = l.strip_prefix(FILE_MARKER) {
            m.file = rest.trim().to_string();
            check_example_file_path(&m.file)?;
        } else if let Some(rest) = l.strip_prefix(BRANCHES_MARKER) {
            m.branches.extend(rest.split(',').map(str::trim).filter(|s| !s.is_empty()).map(String::from));
            if m.branches.is_empty() {
                return Err(format!("{} lists no branch", go_quote(l)));
            }
        } else if let Some(rest) = l.strip_prefix(PROFILE_MARKER) {
            m.profile = rest.trim().to_string();
            if m.profile.is_empty() {
                return Err(format!("{} names no profile", go_quote(l)));
            }
        } else {
            return Ok(m);
        }
    }
    Ok(m)
}

fn go_quote(s: &str) -> String {
    jactionlint_core::gofmt::go_quote(s)
}

/// `checkExampleFilePath`: rejects a path that is not inside the project of the example.
fn check_example_file_path(path: &str) -> Result<(), String> {
    if path.is_empty() {
        return Err("`Example file:` needs the path of the file in the project".into());
    }
    if path.starts_with('/') || path.contains('\\') {
        return Err(format!("the path {} of `Example file:` must be relative and use slashes", go_quote(path)));
    }
    if path.split('/').any(|p| p.is_empty() || p == "." || p == ".." || p == ".git") {
        return Err(format!(
            "the path {} of `Example file:` must not have an empty, \".\", \"..\" or \".git\" part",
            go_quote(path)
        ));
    }
    Ok(())
}

/// A YAML value, as v2 decodes it into `map[string]any` to merge the configurations.
#[derive(Debug, Clone, PartialEq)]
enum Value {
    /// A string, which is written quoted
    Str(String),
    /// A scalar of another type (a boolean, a number, null), which is written as it is
    Plain(String),
    Seq(Vec<Value>),
    /// The keys are sorted, as yaml.Marshal sorts the keys of a Go map
    Map(BTreeMap<String, Value>),
}

fn to_value(n: &Node) -> Result<Value, String> {
    Ok(match n.kind {
        Kind::Document => match n.content.first() {
            Some(c) => to_value(c)?,
            None => Value::Plain("null".into()),
        },
        Kind::Scalar if n.tag == "!!str" || n.tag == "!!binary" || n.style.is_quoted() => Value::Str(n.value.clone()),
        Kind::Scalar if n.style == Style::Literal || n.style == Style::Folded => Value::Str(n.value.clone()),
        Kind::Scalar => Value::Plain(if n.tag == "!!null" { "null".into() } else { n.value.clone() }),
        Kind::Sequence => Value::Seq(n.content.iter().map(|c| to_value(c)).collect::<Result<_, _>>()?),
        Kind::Mapping => {
            let mut m = BTreeMap::new();
            for kv in n.content.chunks(2) {
                let [k, v] = kv else { return Err("a mapping has a key without a value".into()) };
                m.insert(k.value.clone(), to_value(v)?);
            }
            Value::Map(m)
        }
        Kind::Alias => return Err("an alias is not supported in an example config".into()),
    })
}

/// Writes a value in block style, at the indentation of a value of a mapping.
fn write_value(out: &mut String, v: &Value, indent: usize) {
    match v {
        Value::Str(s) => {
            out.push(' ');
            out.push_str(&serde_json::to_string(s).unwrap_or_default());
            out.push('\n');
        }
        Value::Plain(s) => {
            out.push(' ');
            out.push_str(s);
            out.push('\n');
        }
        Value::Seq(items) if items.is_empty() => out.push_str(" []\n"),
        Value::Map(m) if m.is_empty() => out.push_str(" {}\n"),
        Value::Seq(items) => {
            out.push('\n');
            for i in items {
                out.push_str(&" ".repeat(indent));
                out.push('-');
                match i {
                    Value::Map(m) if !m.is_empty() => {
                        out.push('\n');
                        write_map(out, m, indent + 2);
                    }
                    _ => write_value(out, i, indent + 2),
                }
            }
        }
        Value::Map(m) => {
            out.push('\n');
            write_map(out, m, indent);
        }
    }
}

fn write_map(out: &mut String, m: &BTreeMap<String, Value>, indent: usize) {
    for (k, v) in m {
        out.push_str(&" ".repeat(indent));
        out.push_str(&serde_json::to_string(k).unwrap_or_default());
        out.push(':');
        write_value(out, v, indent + 2);
    }
}

fn parse_map(src: &str, what: &str) -> Result<BTreeMap<String, Value>, String> {
    let doc = jactionlint_yaml::load(src)
        .map_err(|e| format!("{what}go-yaml load error at L{}.C{}: {}", e.line, e.column, e.message))?;
    match to_value(&doc.root)? {
        Value::Map(m) => Ok(m),
        Value::Plain(s) if s == "null" => Ok(BTreeMap::new()),
        _ => Err(format!("{what}it is not a mapping")),
    }
}

/// `mergeConfig`: the example configuration with the configuration of the example merged over it. A key of the
/// example replaces the key of the example configuration, and a rule of `rules` replaces the rule of the same ID, so
/// the other rules keep their level.
fn merge_config(base: &str, over: &str) -> Result<String, String> {
    if over.trim().is_empty() {
        return Ok(base.to_string());
    }
    let mut b = parse_map(base, "")?;
    let o = parse_map(over, "the example config is not YAML: ")?;
    for (k, v) in o {
        if k == "rules"
            && let (Some(Value::Map(br)), Value::Map(or)) = (b.get_mut(&k), &v)
        {
            br.extend(or.iter().map(|(id, rc)| (id.clone(), rc.clone())));
            continue;
        }
        b.insert(k, v);
    }
    let mut out = String::new();
    write_map(&mut out, &b, 0);
    Ok(out)
}

/// A temporary directory which is removed when it is dropped.
struct TempDir(PathBuf);

impl TempDir {
    fn new() -> Result<TempDir, String> {
        static N: AtomicUsize = AtomicUsize::new(0);
        let n = N.fetch_add(1, Ordering::Relaxed);
        let nanos = SystemTime::now().duration_since(UNIX_EPOCH).map_or(0, |d| d.subsec_nanos());
        let d = std::env::temp_dir().join(format!("check-checks-{}-{n}-{nanos}", std::process::id()));
        std::fs::create_dir_all(&d).map_err(|e| e.to_string())?;
        // The temporary directory may be a link (macOS), and the project reports the real path
        let d = d.canonicalize().unwrap_or(d);
        Ok(TempDir(d))
    }
}

impl Drop for TempDir {
    fn drop(&mut self) {
        let _ = std::fs::remove_dir_all(&self.0);
    }
}

/// `Actionlint`: lints the example in a project of its own, which has the files of the example and nothing else. The
/// examples in the sections whose headings start with "Dependabot" are Dependabot configuration files, and the ones in
/// the sections whose headings start with "Composite action" are the metadata of an action. The others are workflows.
fn lint_example(ex: &Example) -> Result<String, String> {
    let m = parse_markers(ex.src)?;

    let cfg_yaml = merge_config(jactionlint_wasm::EXAMPLE_CONFIG, ex.config)?;
    let cfg = jactionlint_config::parse_config(cfg_yaml.as_bytes())
        .map_err(|e| format!("the example config is invalid: {e}"))?;

    let mut name = if ex.heading.starts_with("Dependabot") {
        ".github/dependabot.yml"
    } else if ex.heading.starts_with("Composite action") {
        ".github/actions/example/action.yml"
    } else {
        "test.yaml"
    }
    .to_string();
    if !m.file.is_empty() {
        name = m.file.clone();
    }

    let profile = if m.profile.is_empty() { None } else { Some(Profile::parse(&m.profile)?) };

    // The tool runs in the root of this repository, whose testdata the online examples read
    let repo_root = std::env::current_dir().map_err(|e| e.to_string())?;

    let mut opts = LinterOptions {
        config: Some(cfg),
        stdin_file_name: name.clone(),
        shellcheck: if m.no_shell { String::new() } else { "shellcheck".into() },
        pyflakes: "pyflakes".into(),
        color: ColorOption::Never,
        select: m.select.clone(),
        profile,
        // The outputs of the examples must not change when a date of the checks passes (the retirement of a runner
        // label changes the list of the available labels), so they are made as of this day
        now: Some(example_day()),
        ..Default::default()
    };

    if m.online {
        let b = std::fs::read(repo_root.join("testdata").join("online").join("github.json"))
            .map_err(|e| format!("could not read testdata/online/github.json: {e}"))?;
        let c = jactionlint_github::FixtureGitHubClient::new(&b)?;
        opts.online = true;
        opts.github_client = Some(Arc::new(c));
        // The repository whose environments the checks look at, which testdata/online/github.json has. As in v2, it
        // stays set for the examples after this one.
        // SAFETY: the examples are linted one at a time (see `LINT_LOCK`), and no other thread reads the environment
        // meanwhile
        unsafe { std::env::set_var("GITHUB_REPOSITORY", "example/environments") };
    }

    // The project of the example. A message that names a file or a directory of the repository (a local action, a
    // path filter) is about these files, not about the ones of this repository.
    let dir = TempDir::new()?;
    let io = |e: std::io::Error| e.to_string();
    if m.branches.is_empty() {
        std::fs::create_dir_all(dir.0.join(".git")).map_err(io)?;
    } else {
        clone_with_branches(&dir.0, &m.branches)?;
    }
    std::fs::create_dir_all(dir.0.join(".github").join("workflows")).map_err(io)?;
    let mut files = ex.files.clone();
    if !m.file.is_empty() {
        if files.contains_key(&m.file) {
            return Err(format!(
                "the example is the file {}, which an `Example file:` block also gives",
                go_quote(&m.file)
            ));
        }
        files.insert(m.file.clone(), ex.src.to_string());
    }
    for (path, content) in &files {
        let full = dir.0.join(path);
        if let Some(parent) = full.parent() {
            std::fs::create_dir_all(parent).map_err(io)?;
        }
        std::fs::write(&full, content).map_err(io)?;
    }
    let dir_str = dir.0.to_string_lossy().into_owned();
    opts.working_dir = dir_str.clone();

    let project = jactionlint::project::Projects::new().at(&dir_str).map_err(|e| e.to_string())?;
    let root = project.as_ref().map_or(dir_str.clone(), |p| p.root_dir().to_string());

    let (out, buf) = Output::buffer();
    let linter = Linter::new(out, Output::discard(), opts).map_err(|e| e.message)?;
    let errs = linter.lint(&name, ex.src.as_bytes(), project).map_err(|e| e.message)?;
    if errs.is_empty() {
        return Err("the input example caused no error".into());
    }

    // Some messages contain absolute file paths. Replace them not to make the document depend on the current file
    // system.
    Ok(buf.text().replace(&root, "/path/to/repo"))
}

/// `cloneWithBranches`: makes `dir`, which is empty, a clone of a new repository that has the branches. The first one is
/// the default branch, which the remote-tracking branch origin/HEAD names, as after git clone.
fn clone_with_branches(dir: &Path, branches: &[String]) -> Result<(), String> {
    let src = TempDir::new()?;
    let hooks = format!("core.hooksPath={}", src.0.join("no-hooks").display());
    let git = |args: &[&str]| -> Result<(), String> {
        // A hook of the global configuration (core.hooksPath) must not run in the repositories of the example
        let args = [&["-c", hooks.as_str()], args].concat();
        let mut cmd = Command::new("git");
        cmd.args(&args);
        // The variables of a git hook (GIT_DIR, GIT_INDEX_FILE) would point the commands at the repository of the hook
        for (name, _) in std::env::vars_os() {
            if name.to_string_lossy().starts_with("GIT_") {
                cmd.env_remove(name);
            }
        }
        let out = cmd.output().map_err(|e| format!("git {}: {e}", args.join(" ")))?;
        if !out.status.success() {
            let status = out.status.code().map_or_else(|| out.status.to_string(), |c| format!("exit status {c}"));
            let text = [out.stdout, out.stderr].concat();
            return Err(format!("git {}: {status}: {}", args.join(" "), String::from_utf8_lossy(&text)));
        }
        Ok(())
    };
    let (src_dir, dst) = (src.0.to_string_lossy(), dir.to_string_lossy());
    git(&["-C", &src_dir, "init", "-q", &format!("--initial-branch={}", branches[0])])?;
    git(&[
        "-C",
        &src_dir,
        "-c",
        "user.name=example",
        "-c",
        "user.email=example@example.com",
        "-c",
        "commit.gpgsign=false",
        "commit",
        "-q",
        "--no-verify",
        "--allow-empty",
        "-m",
        "init",
    ])?;
    for b in &branches[1..] {
        git(&["-C", &src_dir, "branch", b])?;
    }
    // A path, not a file:// URL, whose escapes would change a path with % in it. The file transport is allowed for this
    // clone only, whatever protocol.file.allow says in the global configuration.
    git(&["-c", "protocol.file.allow=always", "clone", "-q", "--no-local", "--origin", "origin", &src_dir, &dst])
}

/// The examples are linted one at a time: an online example sets an environment variable of the process.
static LINT_LOCK: std::sync::Mutex<()> = std::sync::Mutex::new(());

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum State {
    Init,
    Anchor,
    Heading,
    InputHeader,
    InputBlock,
    AfterInput,
    ExtraHeader,
    ExtraBlock,
    OutputHeader,
    AfterOutput,
    OutputBlock,
    End,
}

impl State {
    fn as_str(self) -> &'static str {
        match self {
            State::Init => "init",
            State::Anchor => "anchor",
            State::Heading => "heading",
            State::InputHeader => "input header",
            State::InputBlock => "input block",
            State::AfterInput => "after input",
            State::ExtraHeader => "example config or file header",
            State::ExtraBlock => "example config or file block",
            State::OutputHeader => "output header",
            State::AfterOutput => "after output",
            State::OutputBlock => "output block",
            State::End => "end",
        }
    }
}

/// `Updater`: the state machine which reads the page line by line and writes it again with the generated parts.
struct Updater {
    prev: State,
    cur: State,
    out: String,
    heading: String,
    input: String,
    /// The `Example config:` and `Example file:` blocks of the example being read
    config: String,
    files: BTreeMap<String, String>,
    extra: String,
    /// The path of the `Example file:` block being read, empty for an `Example config:` block
    extra_path: String,
    lnum: usize,
    ids: BTreeMap<String, usize>,
    headings: BTreeMap<String, usize>,
    first_err: Option<String>,
    quiet: bool,
}

impl Updater {
    fn new(quiet: bool) -> Updater {
        Updater {
            prev: State::Init,
            cur: State::Init,
            out: String::new(),
            heading: String::new(),
            input: String::new(),
            config: String::new(),
            files: BTreeMap::new(),
            extra: String::new(),
            extra_path: String::new(),
            lnum: 0,
            ids: BTreeMap::new(),
            headings: BTreeMap::new(),
            first_err: None,
            quiet,
        }
    }

    fn log(&self, msg: &str) {
        if !self.quiet {
            eprintln!("{msg}");
        }
    }

    fn err(&mut self, e: impl Into<String>) {
        if self.first_err.is_none() {
            self.first_err = Some(format!(
                "error at line {} while generating section {}: {}",
                self.lnum,
                go_quote(&self.heading),
                e.into()
            ));
        }
    }

    fn state(&mut self, s: State, reason: &str) {
        self.log(&format!(
            "{reason} at line {} in section {} ({} -> {})",
            self.lnum,
            go_quote(&self.heading),
            go_quote(self.cur.as_str()),
            go_quote(s.as_str())
        ));
        self.prev = self.cur;
        self.cur = s;
    }

    fn expect(&mut self, states: &[State]) {
        if !states.contains(&self.cur) {
            let names: Vec<String> = states.iter().map(|s| go_quote(s.as_str())).collect();
            let msg = format!("unexpected state {}. expected [{}]", go_quote(self.cur.as_str()), names.join(" "));
            self.err(msg);
        }
    }

    /// Forgets the example that was read, when the next one starts.
    fn reset_example(&mut self) {
        self.input.clear();
        self.config.clear();
        self.files.clear();
    }

    /// `PlaygroundLink`: the link of the playground for the example input, or `current` when it already opens that
    /// input (see the comment of the module).
    fn playground_link(&self, current: &str) -> String {
        let wanted = playground_source(&self.input);
        if decode_link(current).is_some_and(|have| have == wanted.as_bytes()) {
            return current.to_string();
        }
        format!("[Playground]({PLAYGROUND_URL}{})", encode_playground(&wanted))
    }

    fn update(&mut self, l: &str) {
        let is_heading = l.starts_with("## ");
        let is_input_header = l == "Example input:";
        let is_output_header = l == "Output:";
        let is_config_header = l == EXAMPLE_CONFIG_HEADER;
        let is_file_header = l.starts_with(EXAMPLE_FILE_HEADER);
        let is_skip_output = l == "<!-- Skip update output -->";
        let is_skip_playground_link = l == "<!-- Skip playground link -->";
        let is_playground_link = l.starts_with("[Playground](") && l.ends_with(')');

        // Validation
        if is_heading {
            self.expect(&[State::Anchor]);
        } else if is_input_header {
            self.expect(&[State::Heading, State::End]);
        } else if is_output_header || is_config_header || is_file_header {
            self.expect(&[State::AfterInput]);
        } else if is_skip_output {
            self.expect(&[State::OutputHeader]);
        } else if is_skip_playground_link || is_playground_link {
            self.expect(&[State::AfterOutput]);
        }

        // State transition, as the diagram in main.go of v2
        match self.cur {
            State::Init | State::End => {
                if self.cur == State::End && is_input_header {
                    self.state(State::InputHeader, "Found more example input");
                } else if let Some(id) = l.strip_prefix("<a id=\"").and_then(|r| r.strip_suffix("\"></a>")) {
                    if id.is_empty() {
                        self.err("id for <a> tag is empty");
                        return;
                    }
                    if let Some(n) = self.ids.get(id) {
                        let msg = format!("id {} was already used at line {n}", go_quote(id));
                        self.err(msg);
                        return;
                    }
                    self.ids.insert(id.to_string(), self.lnum);
                    self.state(State::Anchor, &format!("Found new <a> ID {id}"));
                }
            }
            State::Anchor => {
                if let Some(h) = l.strip_prefix("## ") {
                    if let Some(n) = self.headings.get(h) {
                        let msg = format!("heading {} was already used at line {n}", go_quote(h));
                        self.err(msg);
                        return;
                    }
                    self.headings.insert(h.to_string(), self.lnum);
                    self.heading = h.to_string();
                    self.state(State::Heading, "Entering new section");
                } else {
                    self.state(
                        self.prev,
                        "Back to previous state because the next line to <a> is not a section heading",
                    );
                    self.update(l);
                    return;
                }
            }
            State::Heading => {
                if is_input_header {
                    self.state(State::InputHeader, "Found example input header");
                }
            }
            State::InputHeader => {
                if l == "```yaml" {
                    self.state(State::InputBlock, "Start code block for input example");
                }
            }
            State::InputBlock => {
                if l == "```" {
                    if self.input.is_empty() {
                        self.err("empty example input is not allowed");
                        return;
                    }
                    self.state(State::AfterInput, "End code block for input example");
                } else {
                    self.input.push_str(l);
                    self.input.push('\n');
                }
            }
            State::AfterInput => {
                if is_output_header {
                    self.state(State::OutputHeader, "Found example output header");
                } else if is_config_header {
                    if !self.config.is_empty() {
                        self.err("an example has one `Example config:` block");
                        return;
                    }
                    self.extra_path.clear();
                    self.state(State::ExtraHeader, "Found example config header");
                } else if let Some(rest) = l.strip_prefix(EXAMPLE_FILE_HEADER) {
                    let path = rest.trim().to_string();
                    if let Err(e) = check_example_file_path(&path) {
                        self.err(e);
                        return;
                    }
                    if self.files.contains_key(&path) {
                        let msg = format!("the file {} of the example is given twice", go_quote(&path));
                        self.err(msg);
                        return;
                    }
                    self.extra_path = path;
                    self.state(State::ExtraHeader, "Found example file header");
                }
            }
            State::ExtraHeader => {
                // The fence of a config is yaml. A file may be of any kind, so its fence may name any language
                if (self.extra_path.is_empty() && l == "```yaml")
                    || (!self.extra_path.is_empty() && l.starts_with("```") && l != "```")
                {
                    self.extra.clear();
                    self.state(State::ExtraBlock, "Start code block for the example config or file");
                }
            }
            State::ExtraBlock => {
                if l != "```" {
                    self.extra.push_str(l);
                    self.extra.push('\n');
                } else {
                    if self.extra_path.is_empty() && self.extra.trim().is_empty() {
                        self.err("an empty `Example config:` block is not allowed");
                        return;
                    }
                    let extra = std::mem::take(&mut self.extra);
                    if self.extra_path.is_empty() {
                        self.config = extra;
                    } else {
                        self.files.insert(self.extra_path.clone(), extra);
                    }
                    self.state(State::AfterInput, "End code block for the example config or file");
                }
            }
            State::OutputHeader => {
                if is_skip_output {
                    self.state(State::AfterOutput, "Skip updating output due to the comment");
                } else if l == "```" {
                    self.state(State::OutputBlock, "Start code block for output");
                }
            }
            State::OutputBlock => {
                if l != "```" {
                    return; // The output block is generated by the linter
                }
                let ex = Example { src: &self.input, heading: &self.heading, config: &self.config, files: &self.files };
                let res = {
                    let _guard = LINT_LOCK.lock().unwrap_or_else(|e| e.into_inner());
                    lint_example(&ex)
                };
                match res {
                    Ok(out) => self.out.push_str(&out),
                    Err(e) => self.err(e),
                }
                self.state(State::AfterOutput, "End code block for output and generate jactionlint output");
            }
            State::AfterOutput => {
                if is_skip_playground_link {
                    self.reset_example();
                    self.state(State::End, "Skip updating playground link due to the comment");
                } else if is_playground_link {
                    let ln = self.playground_link(l);
                    self.out.push_str(&ln);
                    self.out.push('\n');
                    self.reset_example();
                    self.state(State::End, &format!("Generate playground link {ln}"));
                    return;
                }
            }
        }

        self.out.push_str(l);
        self.out.push('\n');
    }

    fn end(self) -> Result<String, String> {
        let mut u = self;
        if u.cur != State::End {
            let msg = format!(
                "unexpected state {} after generating all. this happens when a block is unclosed or some part was missing",
                go_quote(u.cur.as_str())
            );
            u.err(msg);
        }
        u.log(&format!("Scanned {} lines and {} sections", u.lnum, u.headings.len()));
        match u.first_err {
            Some(e) => Err(e),
            None => Ok(u.out),
        }
    }
}

/// The lines of the input as bufio.Scanner of v2 splits them: at `\n`, without a `\r` at the end of a line, and
/// without an empty last line.
fn scan_lines(input: &str) -> impl Iterator<Item = &str> {
    let empty = input.is_empty();
    let input = input.strip_suffix('\n').unwrap_or(input);
    input.split('\n').filter(move |_| !empty).map(|l| l.strip_suffix('\r').unwrap_or(l))
}

/// The input of the playground: the example without the lines whose first non-blank character is `#` (comments and
/// markers), joined by `\n` with no newline at the end.
fn playground_source(input: &str) -> String {
    scan_lines(input).filter(|l| !l.trim().starts_with('#')).collect::<Vec<_>>().join("\n")
}

/// The base64 of the zlib stream of the source, as the playground reads it.
fn encode_playground(src: &str) -> String {
    STANDARD.encode(miniz_oxide::deflate::compress_to_vec_zlib(src.as_bytes(), 9))
}

/// The source which a link line opens, when it is a link to the playground.
fn decode_link(line: &str) -> Option<Vec<u8>> {
    let b64 = line.strip_prefix("[Playground](")?.strip_suffix(')')?.strip_prefix(PLAYGROUND_URL)?;
    let z = STANDARD.decode(b64).ok()?;
    miniz_oxide::inflate::decompress_to_vec_zlib(&z).ok()
}

/// `Update`: the page with the outputs and links of its examples generated again.
fn update(input: &str, quiet: bool) -> Result<String, String> {
    let mut u = Updater::new(quiet);
    for l in scan_lines(input) {
        if u.first_err.is_some() {
            break;
        }
        if l.len() >= MAX_LINE {
            u.err("bufio.Scanner: token too long");
            break;
        }
        u.lnum += 1;
        u.update(l);
    }
    u.end()
}

const USAGE: &str = "Usage: cargo xtask check-checks [FLAGS] FILE

Flags:
  -fix
    \tfix the outdated document automatically
  -quiet
    \tdisable trace logs";

/// The flags of the command, parsed as the flag package of Go does: one or two dashes, `-name=value`, and the first
/// argument which is not a flag ends them.
fn parse_args(args: &[String]) -> crate::Result<Option<(bool, bool, Vec<String>)>> {
    let (mut fix, mut quiet) = (false, false);
    let mut i = 0;
    while i < args.len() {
        let a = &args[i];
        if a == "--" {
            i += 1;
            break;
        }
        if !a.starts_with('-') || a == "-" {
            break;
        }
        let name = a.trim_start_matches('-');
        let (name, value) = match name.split_once('=') {
            Some((n, v)) => (n, Some(v)),
            None => (name, None),
        };
        let value = match value {
            None | Some("true" | "1" | "t" | "T" | "TRUE" | "True") => true,
            Some("false" | "0" | "f" | "F" | "FALSE" | "False") => false,
            Some(v) => {
                return Err(crate::Error::Message(format!(
                    "invalid boolean value {} for -{name}: parse error\n{USAGE}",
                    go_quote(v)
                )));
            }
        };
        match name {
            "fix" => fix = value,
            "quiet" => quiet = value,
            "h" | "help" => {
                eprintln!("{USAGE}");
                return Ok(None);
            }
            _ => return Err(crate::Error::Message(format!("flag provided but not defined: -{name}\n{USAGE}"))),
        }
        i += 1;
    }
    Ok(Some((fix, quiet, args[i..].to_vec())))
}

/// `Main`.
pub fn main(args: &[String]) -> crate::Result {
    let Some((fix, quiet, rest)) = parse_args(args)? else { return Ok(()) };
    if rest.len() != 1 {
        return Err(crate::Error::Message(format!(
            "this command should take exact one file path but got [{}]",
            rest.join(" ")
        )));
    }
    let path = Path::new(&rest[0]);
    let input = std::fs::read(path).map_err(|e| format!("could not read the document file: {e}"))?;
    let input = String::from_utf8(input).map_err(|e| format!("the document file is not UTF-8: {e}"))?;
    if !quiet {
        eprintln!("Read {} bytes from {}", input.len(), go_quote(&rest[0]));
    }

    let out = update(&input, quiet).map_err(crate::Error::Message)?;
    if input == out {
        if !quiet {
            eprintln!("Do nothing because there is no update in {}", go_quote(&rest[0]));
        }
        return Ok(());
    }
    if !fix {
        return Err(crate::Error::Message(format!(
            "checks document has some update. run `cargo xtask check-checks -fix {}` and commit the changes on Linux or macOS. the diff:\n\n{}",
            rest[0],
            jactionlint_fix::diff::unified_diff(&rest[0], &rest[0], input.as_bytes(), out.as_bytes())
        )));
    }
    if !quiet {
        eprintln!("Overwrite the file with the updated content ({} bytes) at {}", out.len(), go_quote(&rest[0]));
    }
    std::fs::write(path, out)?;
    Ok(())
}

#[cfg(test)]
mod tests;
