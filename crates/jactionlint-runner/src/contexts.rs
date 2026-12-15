//! The contexts that expressions see (contexts.go) and what they are built from: the checkout (gitinfo.go).

use std::collections::BTreeMap;
use std::sync::{Arc, LazyLock};
use std::time::Duration;

use jactionlint_expr::eval::{self, Env, Value};
use jactionlint_workflow::ast::{Event, Workflow, WorkflowDispatchEventInputType};
use regex::Regex;

use crate::platform::host_platform;

/// `repoInfo`: what the github context needs to know about the checkout.
#[derive(Debug, Clone, Default)]
pub struct RepoInfo {
    pub root: String,
    /// From the remote "origin"; "local"/<dir name> when there is none.
    pub owner: String,
    pub name: String,
    pub sha: String,
    /// "" on a detached head.
    pub branch: String,
    pub tag: String,
    pub default_branch: String,
    pub actor: String,
    /// https://github.com or the host of origin.
    pub server: String,
}

/// `Inputs`: everything the contexts are built from, apart from the progress of the run.
#[derive(Debug, Clone, Default)]
pub struct Inputs {
    pub repo: RepoInfo,
    pub event: String,
    /// github.event; synthesized when `None`.
    pub event_data: Option<Value>,
    /// The name of the workflow.
    pub workflow: String,
    /// The path relative to the root.
    pub workflow_path: String,
    /// workflow_dispatch / workflow_call inputs.
    pub inputs: Option<BTreeMap<String, Value>>,
    /// The -i values as given.
    pub passed: Vec<(String, String)>,
    pub vars: Option<BTreeMap<String, Value>>,
    pub secrets: Option<BTreeMap<String, Value>>,
    /// Workflow-level env, filled by the caller.
    pub env: Option<BTreeMap<String, Value>>,
    pub token: String,
    pub workspace: String,
    pub temp: String,
    pub tool_cache: String,
}

/// `githubContext`.
pub fn github_context(input: &Inputs) -> Value {
    let ri = &input.repo;
    let (mut r#ref, mut ref_name, mut ref_type);
    (ref_name, ref_type) = (ri.branch.clone(), "branch");
    if !ri.branch.is_empty() {
        r#ref = format!("refs/heads/{}", ri.branch);
    } else if !ri.tag.is_empty() {
        (r#ref, ref_name, ref_type) = (format!("refs/tags/{}", ri.tag), ri.tag.clone(), "tag");
    } else {
        (r#ref, ref_name) = (format!("refs/heads/{}", ri.default_branch), ri.default_branch.clone());
    }
    let (mut head_ref, mut base_ref) = (String::new(), String::new());
    if input.event.starts_with("pull_request") {
        (head_ref, base_ref) = (ref_name.clone(), ri.default_branch.clone());
        (r#ref, ref_name) = ("refs/pull/1/merge".to_string(), "1/merge".to_string());
    }
    let event = match &input.event_data {
        Some(e) => e.clone(),
        None => synthetic_event(&input.event, ri, &r#ref, &ref_name, input.inputs.as_ref()),
    };
    let api = api_url(&ri.server);
    let s = |v: &str| Value::String(v.to_string());
    let mut m: BTreeMap<String, Value> = BTreeMap::new();
    for (k, v) in [
        ("action", s("")),
        ("action_path", s("")),
        ("actor", s(&ri.actor)),
        ("actor_id", s("0")),
        ("api_url", s(&api)),
        ("base_ref", s(&base_ref)),
        ("env", s("")),
        ("event", event),
        ("event_name", s(&input.event)),
        ("event_path", s("")),
        ("graphql_url", s(&format!("{api}/graphql"))),
        ("head_ref", s(&head_ref)),
        ("job", s("")),
        ("output", s("")),
        ("path", s("")),
        ("ref", s(&r#ref)),
        ("ref_name", s(&ref_name)),
        ("ref_protected", Value::Bool(false)),
        ("ref_type", s(ref_type)),
        ("repository", s(&format!("{}/{}", ri.owner, ri.name))),
        ("repository_id", s("0")),
        ("repository_owner", s(&ri.owner)),
        ("repositoryurl", s(&format!("{}/{}/{}.git", ri.server, ri.owner, ri.name))),
        ("retention_days", s("90")),
        ("run_attempt", s("1")),
        ("run_id", s("1")),
        ("run_number", s("1")),
        ("secret_source", s("None")),
        ("server_url", s(&ri.server)),
        ("sha", s(&ri.sha)),
        ("state", s("")),
        ("step_summary", s("")),
        ("token", s(&input.token)),
        ("triggering_actor", s(&ri.actor)),
        ("workflow", s(&input.workflow)),
        ("workflow_ref", s(&format!("{}/{}/{}@{}", ri.owner, ri.name, input.workflow_path, r#ref))),
        ("workflow_sha", s(&ri.sha)),
        ("workspace", s(&input.workspace)),
    ] {
        m.insert(k.to_string(), v);
    }
    Value::object(m)
}

fn api_url(server: &str) -> String {
    if server == "https://github.com" { "https://api.github.com".to_string() } else { format!("{server}/api/v3") }
}

/// `runnerContext`.
fn runner_context(input: &Inputs) -> Value {
    let host = host_platform();
    Value::object_from([
        ("os", host.runner_os()),
        ("arch", host.runner_arch()),
        ("name", "jactionlint".to_string()),
        ("environment", "self-hosted".to_string()),
        ("temp", input.temp.clone()),
        ("tool_cache", input.tool_cache.clone()),
        ("debug", String::new()),
    ])
}

fn or_empty(m: &Option<BTreeMap<String, Value>>) -> Value {
    Value::object(m.clone().unwrap_or_default())
}

/// `BaseEnv`: the environment of the contexts which exist before any job starts.
pub fn base_env(input: &Inputs) -> Env {
    let workspace = input.workspace.clone();
    let mut env = Env {
        hash_files: Some(Arc::new(move |p: &[String]| crate::hashfiles::hash_files(&workspace, p))),
        ..Env::default()
    };
    env.contexts.insert("github".into(), github_context(input));
    env.contexts.insert("runner".into(), runner_context(input));
    env.contexts.insert("vars".into(), or_empty(&input.vars));
    env.contexts.insert("secrets".into(), or_empty(&input.secrets));
    env.contexts.insert("env".into(), or_empty(&input.env));
    env.contexts.insert("inputs".into(), or_empty(&input.inputs));
    env
}

/// `loadEvent`: reads --event-file.
pub fn load_event(path: &str) -> Result<Option<Value>, String> {
    let b = std::fs::read(path).map_err(|e| crate::util::path_error("open", path, &e))?;
    let s = String::from_utf8_lossy(&b);
    // json.Unmarshal into a map: anything but an object (or null, which leaves the map nil) is an error
    let v = eval::from_json(&s).map_err(|e| format!("{path}: {e}"))?;
    match v {
        Value::Object(_) => Ok(Some(v)),
        Value::Null => Ok(None),
        _ => Err(format!(
            "{path}: json: cannot unmarshal {} into Go value of type map[string]interface {{}}",
            json_kind(&v)
        )),
    }
}

fn json_kind(v: &Value) -> &'static str {
    match v {
        Value::Array(_) => "array",
        Value::String(_) => "string",
        Value::Number(_) => "number",
        Value::Bool(_) => "bool",
        _ => "object",
    }
}

/// `syntheticEvent`: a small but well-formed payload for the event, so that expressions such as
/// github.event.pull_request.head.ref or github.event.repository.default_branch have a value. --event-file replaces it.
fn synthetic_event(
    event: &str,
    ri: &RepoInfo,
    r#ref: &str,
    _ref_name: &str,
    inputs: Option<&BTreeMap<String, Value>>,
) -> Value {
    let owner = Value::object_from([("login", ri.owner.as_str()), ("type", "User")]);
    let mut repo: BTreeMap<String, Value> = BTreeMap::new();
    repo.insert("name".into(), ri.name.clone().into());
    repo.insert("full_name".into(), format!("{}/{}", ri.owner, ri.name).into());
    repo.insert("owner".into(), owner);
    repo.insert("private".into(), false.into());
    repo.insert("default_branch".into(), ri.default_branch.clone().into());
    repo.insert("html_url".into(), format!("{}/{}/{}", ri.server, ri.owner, ri.name).into());
    let repo = Value::object(repo);
    let sender = Value::object_from([("login", ri.actor.as_str()), ("type", "User")]);
    let mut ev: BTreeMap<String, Value> = BTreeMap::new();
    ev.insert("repository".into(), repo.clone());
    ev.insert("sender".into(), sender.clone());
    let mut put = |k: &str, v: Value| {
        ev.insert(k.to_string(), v);
    };
    if event == "push" {
        put("ref", r#ref.into());
        put("before", "0".repeat(40).into());
        put("after", ri.sha.clone().into());
        put("created", false.into());
        put("deleted", false.into());
        put("forced", false.into());
        let author = Value::object_from([("name", ri.actor.as_str())]);
        let mut hc: BTreeMap<String, Value> = BTreeMap::new();
        hc.insert("id".into(), ri.sha.clone().into());
        hc.insert("message".into(), "".into());
        hc.insert("author".into(), author);
        put("head_commit", Value::object(hc));
        put("commits", Value::array(Vec::new()));
        put("pusher", Value::object_from([("name", ri.actor.as_str())]));
    } else if event.starts_with("pull_request") {
        put("action", "synchronize".into());
        put("number", 1.0.into());
        let side = |r: &str| {
            let mut m: BTreeMap<String, Value> = BTreeMap::new();
            m.insert("ref".into(), r.into());
            m.insert("sha".into(), ri.sha.clone().into());
            m.insert("repo".into(), repo.clone());
            Value::object(m)
        };
        let mut pr: BTreeMap<String, Value> = BTreeMap::new();
        pr.insert("number".into(), 1.0.into());
        pr.insert("title".into(), "".into());
        pr.insert("state".into(), "open".into());
        pr.insert("draft".into(), false.into());
        pr.insert("merged".into(), false.into());
        pr.insert("user".into(), sender.clone());
        pr.insert("labels".into(), Value::array(Vec::new()));
        pr.insert("head".into(), side(&ri.branch));
        pr.insert("base".into(), side(&ri.default_branch));
        put("pull_request", Value::object(pr));
    } else if event == "workflow_dispatch" {
        put("ref", r#ref.into());
        // github.event.inputs holds the inputs as strings, whatever their type
        let strs: BTreeMap<String, Value> =
            inputs.into_iter().flatten().map(|(k, v)| (k.clone(), Value::String(eval::to_string(v)))).collect();
        put("inputs", Value::object(strs));
        put("workflow", "".into());
    } else if event == "schedule" {
        let mut m: BTreeMap<String, Value> = BTreeMap::new();
        m.insert("schedule".into(), "0 0 * * *".into());
        m.insert("repository".into(), repo);
        return Value::object(m);
    } else if event == "release" {
        put("action", "published".into());
        let mut rel: BTreeMap<String, Value> = BTreeMap::new();
        rel.insert("tag_name".into(), ri.tag.clone().into());
        rel.insert("name".into(), ri.tag.clone().into());
        rel.insert("prerelease".into(), false.into());
        rel.insert("draft".into(), false.into());
        put("release", Value::object(rel));
    } else if event == "issues" || event == "issue_comment" {
        put("action", "opened".into());
        let mut is: BTreeMap<String, Value> = BTreeMap::new();
        is.insert("number".into(), 1.0.into());
        is.insert("title".into(), "".into());
        is.insert("body".into(), "".into());
        is.insert("labels".into(), Value::array(Vec::new()));
        is.insert("user".into(), sender);
        put("issue", Value::object(is));
    }
    Value::object(ev)
}

impl Inputs {
    /// `applyDispatch`: fills the inputs context of a workflow_dispatch run: the default of each declared input, then
    /// the values given with -i, converted to the type the workflow declares.
    pub fn apply_dispatch(&mut self, w: &Workflow) {
        if self.event != "workflow_dispatch" {
            return;
        }
        let mut out: BTreeMap<String, Value> = BTreeMap::new();
        let mut declared: Vec<String> = Vec::new();
        for ev in w.on.iter().flatten() {
            let Event::WorkflowDispatch(wd) = ev else { continue };
            for (key, d) in wd.inputs.iter().flatten() {
                let name = d.name.value.clone();
                let _ = key;
                declared.push(crate::util::lower(&name));
                let mut raw: Option<String> = None;
                for (k, v) in &self.passed {
                    if crate::util::equal_fold(k, &name) {
                        raw = Some(v.clone());
                    }
                }
                if raw.is_none()
                    && let Some(def) = &d.default
                {
                    raw = Some(def.value.clone());
                }
                let Some(raw) = raw else { continue };
                let v = match d.ty {
                    WorkflowDispatchEventInputType::Boolean => {
                        Value::Bool(crate::util::equal_fold(crate::util::trim_space(&raw), "true"))
                    }
                    WorkflowDispatchEventInputType::Number => Value::Number(eval::to_number(&Value::String(raw))),
                    _ => Value::String(raw),
                };
                out.insert(name, v);
            }
        }
        for (k, v) in &self.passed {
            if !declared.contains(&crate::util::lower(k)) {
                out.insert(k.clone(), Value::String(v.clone()));
            }
        }
        self.inputs = Some(out);
    }
}

static RE_REMOTE: LazyLock<Regex> = LazyLock::new(|| {
    Regex::new(r"(?i)^(?:https?://|ssh://)?(?:[^@/]+@)?([^/:]+)[:/]+([^/\s]+)/([^/\s]+?)(?:\.git)?/?$").unwrap()
});

/// `git`: the trimmed output of a git command in the repository, or "" when it fails.
pub(crate) fn git(root: &str, args: &[&str]) -> String {
    let mut cmd = std::process::Command::new("git");
    cmd.arg("-C").arg(root).args(args).env("GIT_OPTIONAL_LOCKS", "0");
    cmd.stdin(std::process::Stdio::null()).stderr(std::process::Stdio::null());
    match crate::proc::output_timeout(cmd, Duration::from_secs(10)) {
        Some(out) if out.status.success() => crate::util::trim_space(&String::from_utf8_lossy(&out.stdout)).to_string(),
        _ => String::new(),
    }
}

/// `readRepoInfo`.
pub fn read_repo_info(root: &str) -> RepoInfo {
    let mut ri = RepoInfo {
        root: root.to_string(),
        owner: "local".to_string(),
        name: base_name(root),
        sha: "0".repeat(40),
        server: "https://github.com".to_string(),
        default_branch: "main".to_string(),
        ..RepoInfo::default()
    };
    let sha = git(root, &["rev-parse", "HEAD"]);
    if !sha.is_empty() {
        ri.sha = sha;
    }
    ri.branch = git(root, &["symbolic-ref", "-q", "--short", "HEAD"]);
    if ri.branch.is_empty() {
        ri.tag = git(root, &["describe", "--tags", "--exact-match"]);
    }
    let url = git(root, &["config", "--get", "remote.origin.url"]);
    if !url.is_empty()
        && let Some(m) = RE_REMOTE.captures(&url)
    {
        ri.owner = m[2].to_string();
        ri.name = m[3].to_string();
        let h = crate::util::lower(&m[1]);
        if h != "github.com" {
            ri.server = format!("https://{h}");
        }
    }
    let def = git(root, &["symbolic-ref", "-q", "--short", "refs/remotes/origin/HEAD"]);
    if let Some(d) = def.strip_prefix("origin/") {
        ri.default_branch = d.to_string();
    }
    ri.actor = git(root, &["config", "user.name"]);
    if ri.actor.is_empty() {
        ri.actor = current_user();
    }
    if ri.actor.is_empty() {
        ri.actor = "local".to_string();
    }
    ri
}

/// `user.Current().Username`.
fn current_user() -> String {
    #[cfg(unix)]
    {
        // getpwuid_r of the real user, as os/user does with cgo; $USER is what it falls back to without
        let uid = unsafe { libc::getuid() };
        let mut buf = vec![0 as libc::c_char; 4096];
        let mut pwd: libc::passwd = unsafe { std::mem::zeroed() };
        let mut result: *mut libc::passwd = std::ptr::null_mut();
        let rc = unsafe { libc::getpwuid_r(uid, &mut pwd, buf.as_mut_ptr(), buf.len(), &mut result) };
        if rc == 0 && !result.is_null() && !pwd.pw_name.is_null() {
            let name = unsafe { std::ffi::CStr::from_ptr(pwd.pw_name) };
            return name.to_string_lossy().into_owned();
        }
        std::env::var("USER").unwrap_or_default()
    }
    #[cfg(not(unix))]
    {
        std::env::var("USERNAME").unwrap_or_default()
    }
}

/// `baseName`.
fn base_name(p: &str) -> String {
    let p = p.trim_end_matches(['/', '\\']);
    match p.rfind(['/', '\\']) {
        Some(i) => p[i + 1..].to_string(),
        None => p.to_string(),
    }
}
