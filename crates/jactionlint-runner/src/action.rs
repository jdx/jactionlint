//! Actions (action.go): their metadata, where their files come from, and JavaScript and composite actions.

use std::collections::BTreeMap;
use std::sync::Arc;
use std::time::Instant;

use jactionlint_expr::eval::{self, Env, Value};
use jactionlint_workflow::ast::{ExecAction, Step};
use jactionlint_workflow::uses::{UsesKind, UsesRef};
use jactionlint_yaml::{Kind, Node};

use crate::ctx::Context;
use crate::engine::{lock, sanitize_name};
use crate::explain::explain_ref;
use crate::job::{CANCEL_GRACE, JobRun, StepResult, probe_files};
use crate::printer::Label;
use crate::step::{Effects, Emit};
use crate::util::{base, equal_fold, in_dir, is_abs, join2, lower};

/// `maxComposite`: how deep composite actions may call composite actions.
const MAX_COMPOSITE: usize = 10;

/// `inputDef`.
#[derive(Debug, Clone, Default)]
pub(crate) struct InputDef {
    pub(crate) default: String,
    pub(crate) has_default: bool,
    #[allow(dead_code)]
    pub(crate) required: bool,
}

/// `actionMeta`: the content of an action.yml that the runner needs.
#[derive(Debug, Clone, Default)]
pub(crate) struct ActionMeta {
    pub(crate) name: String,
    /// By lower-case name.
    pub(crate) inputs: BTreeMap<String, InputDef>,
    /// Composite actions: the expression of each output.
    pub(crate) outputs: BTreeMap<String, String>,
    pub(crate) using: String,
    pub(crate) main: String,
    pub(crate) pre: String,
    pub(crate) post: String,
    pub(crate) pre_if: String,
    pub(crate) post_if: String,
    pub(crate) image: String,
    // Docker actions
    pub(crate) entrypoint: String,
    pub(crate) args: Vec<String>,
    pub(crate) env: Option<BTreeMap<String, String>>,
    /// Composite.
    pub(crate) steps: Vec<Step>,
}

/// The errors of a decode, as yaml.v4 collects them (`yaml: unmarshal errors:`).
struct Decoder {
    errors: Vec<String>,
}

/// `!!str` and the like as the message of yaml names them.
fn node_tag(n: &Node) -> &str {
    match n.kind {
        Kind::Mapping => "!!map",
        Kind::Sequence => "!!seq",
        _ => &n.tag,
    }
}

impl Decoder {
    /// The error for a node of the wrong kind. It names the tag of the node and not its value, which yaml.v4 quotes
    /// (its first seven characters): the file may not be one the repository meant as metadata, and its text must not
    /// reach the output of the run.
    fn mismatch(&mut self, n: &Node, into: &str) {
        self.errors.push(format!("line {}: cannot unmarshal {} into {into}", n.line, node_tag(n)));
    }

    /// Decodes a node into a Go string.
    fn string(&mut self, n: &Node) -> String {
        match n.kind {
            Kind::Scalar if n.is_null() => String::new(),
            Kind::Scalar => n.value.clone(),
            _ => {
                self.mismatch(n, "string");
                String::new()
            }
        }
    }

    /// Decodes a node into a Go bool.
    fn bool(&mut self, n: &Node) -> bool {
        if n.kind == Kind::Scalar {
            if n.is_null() {
                return false;
            }
            if n.tag == "!!bool" {
                return matches!(n.value.as_str(), "true" | "True" | "TRUE");
            }
            if n.tag == "!!str" {
                match n.value.as_str() {
                    "y" | "Y" | "yes" | "Yes" | "YES" | "on" | "On" | "ON" => return true,
                    "n" | "N" | "no" | "No" | "NO" | "off" | "Off" | "OFF" => return false,
                    _ => {}
                }
            }
        }
        self.mismatch(n, "bool");
        false
    }

    /// The pairs of a mapping; None (and an error) for another kind, None without one for null.
    fn mapping<'a>(&mut self, n: &'a Node, into: &str) -> Option<Vec<(&'a Node, &'a Node)>> {
        match n.kind {
            Kind::Mapping => Some(n.content.chunks(2).filter(|c| c.len() == 2).map(|c| (&*c[0], &*c[1])).collect()),
            Kind::Scalar if n.is_null() => None,
            _ => {
                self.mismatch(n, into);
                None
            }
        }
    }
}

/// `scalarString` of a value decoded into `any`: nil is "", numbers as the expressions show them.
fn any_string(n: &Node) -> Option<String> {
    match n.kind {
        Kind::Scalar => match n.tag.as_str() {
            "!!null" => None,
            "!!bool" => {
                Some(if matches!(n.value.as_str(), "true" | "True" | "TRUE") { "true" } else { "false" }.into())
            }
            "!!int" => Some(match parse_go_int(&n.value) {
                Some(i) => i.to_string(),
                None => jactionlint_core::gofmt::go_parse_float(&n.value.replace('_', ""))
                    .map_or_else(|_| n.value.clone(), eval::format_number),
            }),
            "!!float" => Some(match crate::value::parse_yaml_number(&n.value) {
                Some(f) => eval::format_number(f),
                None => n.value.clone(),
            }),
            _ => Some(n.value.clone()),
        },
        Kind::Sequence => Some(format!(
            "[{}]",
            n.content.iter().map(|c| any_string(c).unwrap_or_else(|| "<nil>".into())).collect::<Vec<_>>().join(" ")
        )),
        Kind::Mapping => {
            let mut pairs: Vec<String> = n
                .content
                .chunks(2)
                .filter(|c| c.len() == 2)
                .map(|c| {
                    format!(
                        "{}:{}",
                        any_string(&c[0]).unwrap_or_else(|| "<nil>".into()),
                        any_string(&c[1]).unwrap_or_else(|| "<nil>".into())
                    )
                })
                .collect();
            pairs.sort();
            Some(format!("map[{}]", pairs.join(" ")))
        }
        _ => Some(String::new()),
    }
}

/// `strconv.ParseInt(s, 0, 64)` after the underscores of YAML are removed.
fn parse_go_int(s: &str) -> Option<i64> {
    let s = s.replace('_', "");
    let (neg, body) = match s.strip_prefix('-') {
        Some(b) => (true, b.to_string()),
        None => (false, s.strip_prefix('+').unwrap_or(&s).to_string()),
    };
    let (radix, digits) = if let Some(d) = body.strip_prefix("0x").or_else(|| body.strip_prefix("0X")) {
        (16, d.to_string())
    } else if let Some(d) = body.strip_prefix("0o").or_else(|| body.strip_prefix("0O")) {
        (8, d.to_string())
    } else if let Some(d) = body.strip_prefix("0b").or_else(|| body.strip_prefix("0B")) {
        (2, d.to_string())
    } else if body.len() > 1 && body.starts_with('0') {
        (8, body[1..].to_string())
    } else {
        (10, body)
    };
    if digits.is_empty() || digits.starts_with(['+', '-']) {
        return None;
    }
    let v = i128::from_str_radix(&digits, radix).ok()?;
    let v = if neg { -v } else { v };
    i64::try_from(v).ok()
}

/// `loadActionMeta`: reads action.yml or action.yaml from a directory. An earlier step can write the directory of a
/// local action, so the file is read only if it is a regular file ([`crate::util::read_regular_file`]): a named pipe
/// there would block the runner for ever. Anything else is passed over like a missing file. v2 reads it whatever it
/// is.
///
/// With `workspace` (a local action, whose directory lies in it), the file is opened from the workspace one name at a
/// time ([`crate::util::open_file_beneath`]): a link on the way, which the repository or an earlier step may have
/// made, is followed only while it stays in the workspace. One that leads out, to a private file of this machine
/// say, fails the step, so the runner does not read, outside the sandbox, a file that the steps cannot. v2 follows
/// it.
pub(crate) fn load_action_meta(d: &str, workspace: Option<&str>) -> Result<ActionMeta, String> {
    let mut b = None;
    for name in ["action.yml", "action.yaml"] {
        let p = join2(d, name);
        let r = match workspace.and_then(|w| crate::util::rel(w, &p).map(|r| (w, r))) {
            Some((w, r)) => crate::util::read_file_beneath(w, &r),
            None if workspace.is_some() => return Err(format!("{p} is outside the workspace")),
            None => crate::util::read_regular_file(&p),
        };
        match r {
            Ok(x) => {
                b = Some(x);
                break;
            }
            Err(e) if crate::util::leads_outside(&e) => {
                return Err(format!("{p} resolves outside the workspace (a symlink?)"));
            }
            Err(_) => {}
        }
    }
    let Some(b) = b else { return Err(format!("{d} has no action.yml or action.yaml")) };
    let src = jactionlint_yaml::decode(&b).map_err(|e| format!("action.yml: yaml: {}", e.message))?;
    let doc = jactionlint_yaml::load(&src).map_err(|e| format!("action.yml: yaml: line {}: {}", e.line, e.message))?;
    let mut m = ActionMeta::default();
    let mut dec = Decoder { errors: Vec::new() };
    if let Some(root) = doc.root.content.first() {
        for (k, v) in dec.mapping(root, "runner.rawAction").unwrap_or_default() {
            match k.value.as_str() {
                "name" => m.name = dec.string(v),
                "inputs" => {
                    for (ik, iv) in dec.mapping(v, "map[string]struct { Default interface {} \"yaml:\\\"default\\\"\"; Required bool \"yaml:\\\"required\\\"\" }").unwrap_or_default() {
                        let mut def = InputDef::default();
                        for (fk, fv) in dec.mapping(iv, "struct { Default interface {} \"yaml:\\\"default\\\"\"; Required bool \"yaml:\\\"required\\\"\" }").unwrap_or_default() {
                            match fk.value.as_str() {
                                "default" => {
                                    let s = any_string(fv);
                                    def.has_default = s.is_some();
                                    def.default = s.unwrap_or_default();
                                }
                                "required" => def.required = dec.bool(fv),
                                _ => {}
                            }
                        }
                        m.inputs.insert(lower(&ik.value), def);
                    }
                }
                "outputs" => {
                    for (ok, ov) in dec.mapping(v, "map[string]struct { Value interface {} \"yaml:\\\"value\\\"\" }").unwrap_or_default() {
                        let mut val = String::new();
                        for (fk, fv) in dec.mapping(ov, "struct { Value interface {} \"yaml:\\\"value\\\"\" }").unwrap_or_default() {
                            if fk.value == "value" {
                                val = any_string(fv).unwrap_or_default();
                            }
                        }
                        m.outputs.insert(ok.value.clone(), val);
                    }
                }
                "runs" => {
                    for (rk, rv) in dec.mapping(v, "struct { Using string \"yaml:\\\"using\\\"\"; ... }").unwrap_or_default() {
                        match rk.value.as_str() {
                            "using" => m.using = dec.string(rv),
                            "main" => m.main = dec.string(rv),
                            "pre" => m.pre = dec.string(rv),
                            "post" => m.post = dec.string(rv),
                            "pre-if" => m.pre_if = any_string(rv).unwrap_or_default(),
                            "post-if" => m.post_if = any_string(rv).unwrap_or_default(),
                            "image" => m.image = dec.string(rv),
                            "entrypoint" => m.entrypoint = dec.string(rv),
                            "args" => match rv.kind {
                                Kind::Sequence => {
                                    m.args = rv.content.iter().map(|a| any_string(a).unwrap_or_default()).collect();
                                }
                                Kind::Scalar if rv.is_null() => {}
                                _ => dec.mismatch(rv, "[]interface {}"),
                            },
                            "env" => {
                                let pairs = dec.mapping(rv, "map[string]interface {}").unwrap_or_default();
                                if !pairs.is_empty() {
                                    m.env = Some(
                                        pairs
                                            .into_iter()
                                            .map(|(ek, evv)| (ek.value.clone(), any_string(evv).unwrap_or_default()))
                                            .collect(),
                                    );
                                }
                            }
                            _ => {}
                        }
                    }
                }
                _ => {}
            }
        }
    }
    if !dec.errors.is_empty() {
        return Err(format!("action.yml: yaml: unmarshal errors:\n  {}", dec.errors.join("\n  ")));
    }
    if equal_fold(&m.using, "composite") {
        let (w, errs) = jactionlint_workflow::parse_action(&src);
        let Some(w) = w.filter(|_| errs.is_empty()) else {
            let msg = errs.first().map_or_else(|| "invalid composite action".to_string(), |e| e.message.clone());
            return Err(format!("action.yml: {msg}"));
        };
        for j in w.jobs.iter().flat_map(|m| m.values()) {
            if j.composite {
                m.steps = j.steps.clone().unwrap_or_default();
            }
        }
    }
    Ok(m)
}

/// `resolvedAction`: an action whose files are on disk.
#[derive(Debug, Clone, Default)]
pub(crate) struct ResolvedAction {
    /// The directory with action.yml.
    pub(crate) dir: String,
    pub(crate) local: bool,
    pub(crate) owner: String,
    pub(crate) repo: String,
    pub(crate) r#ref: String,
    pub(crate) sha: String,
    pub(crate) spec: String,
}

/// `actionScope`: the state of the composite action that the steps of a scope belong to.
#[derive(Debug, Clone)]
pub(crate) struct ActionScope {
    pub(crate) ra: ResolvedAction,
    pub(crate) id: String,
}

/// What runs a whole post step (the native cache shim).
pub(crate) type PostRun = Arc<dyn Fn(&Context) -> (StepResult, Option<Effects>) + Send + Sync>;

/// `postStep`: the post: of a JavaScript action, run at the end of the job.
#[derive(Clone)]
pub(crate) struct PostStep {
    pub(crate) n: Label,
    pub(crate) name: String,
    pub(crate) step: Step,
    pub(crate) ra: ResolvedAction,
    pub(crate) meta: Option<Arc<ActionMeta>>,
    pub(crate) inputs: BTreeMap<String, String>,
    pub(crate) state: BTreeMap<String, String>,
    /// When set, the whole post step (the native cache shim); the fields above are for JavaScript actions.
    pub(crate) run: Option<PostRun>,
}

/// `actionEnv` of a scope.
fn scope_env(scope: Option<&ActionScope>) -> BTreeMap<String, String> {
    let mut env = BTreeMap::new();
    let Some(a) = scope else { return env };
    env.insert("GITHUB_ACTION_PATH".to_string(), a.ra.dir.clone());
    env.insert("GITHUB_ACTION".to_string(), a.id.clone());
    if !a.ra.local {
        env.insert("GITHUB_ACTION_REPOSITORY".to_string(), format!("{}/{}", a.ra.owner, a.ra.repo));
        env.insert("GITHUB_ACTION_REF".to_string(), a.ra.r#ref.clone());
    }
    env
}

/// `inputEnv`: the INPUT_* variables of a JavaScript action.
pub(crate) fn input_env(inputs: &BTreeMap<String, String>) -> BTreeMap<String, String> {
    inputs.iter().map(|(k, v)| (format!("INPUT_{}", crate::util::upper(&k.replace(' ', "_"))), v.clone())).collect()
}

/// `actionLabel`.
fn action_label(step: &Step, ra: &ResolvedAction) -> String {
    match &step.name {
        Some(n) if !n.value.is_empty() => n.value.clone(),
        _ => ra.spec.clone(),
    }
}

/// The paths that a step running the scripts of a JavaScript action may read in addition to its policy: the
/// directory of a downloaded action, and with `probe` the package.json files above it that node looks for.
///
/// A local action gets none. Its directory is in the workspace copy, which every step can read already, and which
/// every step can also change: the sandbox grants a path where its links lead, so a step that replaced the directory
/// by a link (after the runner read action.yml, or before the post step) would open the link's target, such as the
/// user's home. v2 grants the directory of a local action too.
pub(crate) fn action_read_grants(ra: &ResolvedAction, probe: bool, writable: &[String]) -> Vec<String> {
    if ra.local {
        return Vec::new();
    }
    let mut out = vec![ra.dir.clone()];
    if probe {
        out.extend(probe_files(&[&ra.dir], writable));
    }
    out
}

/// `sandboxPathDirs`: the absolute directories of a PATH.
pub(crate) fn sandbox_path_dirs(p: &str) -> Vec<String> {
    let sep = if cfg!(windows) { ';' } else { ':' };
    p.split(sep).filter(|d| !d.is_empty() && is_abs(d)).map(str::to_string).collect()
}

impl JobRun {
    /// `actionEnv`.
    pub(crate) fn action_env(&self) -> BTreeMap<String, String> {
        scope_env(self.action.as_ref())
    }

    /// `actionDirs`: the directories with the code of downloaded actions, which steps may read and run.
    pub(crate) fn action_dirs(&self) -> Vec<String> {
        match crate::rundir::state_dir() {
            Ok(st) => vec![join2(&st, "actions")],
            Err(_) => Vec::new(),
        }
    }

    /// `resolveAction`: finds the files of an action. A repository action is downloaded at its commit into the
    /// cache, and only when the ref is a full SHA, unless --trust-actions allows resolving a tag or branch.
    pub(crate) fn resolve_action(
        &self,
        ctx: &Context,
        r: &UsesRef,
        say: &dyn Fn(&str),
    ) -> Result<ResolvedAction, String> {
        match r.kind {
            UsesKind::Local => {
                let mut p = r.path.clone();
                if p.is_empty() {
                    p = r.raw.strip_prefix("./").unwrap_or(&r.raw).to_string();
                }
                let d = join2(&self.work, p.strip_prefix("./").unwrap_or(&p));
                if !in_dir(&self.work, &d) {
                    return Err(format!("{} points outside the repository", r.raw));
                }
                Ok(ResolvedAction { dir: d, local: true, spec: r.raw.clone(), ..Default::default() })
            }
            UsesKind::Action => {
                let mut sha = r.reference.clone();
                if !crate::fetch::is_sha(&r.reference) {
                    if !self.e.cfg.trust_actions {
                        return Err(format!(
                            "{} is not pinned to a commit SHA. jactionlint run executes the code of an action, so it only runs pinned actions by default. Pin it to a full commit SHA, or pass --trust-actions to run the commit that {} points to now{}",
                            r.raw,
                            jactionlint_core::gofmt::go_quote(&r.reference),
                            explain_ref("unpinned-action")
                        ));
                    }
                    sha = crate::fetch::resolve_ref(ctx, &r.owner, &r.repo, &r.reference)?;
                    say(&format!("{}/{}@{} is {sha}", r.owner, r.repo, r.reference));
                }
                let state = crate::rundir::state_dir()?;
                let (d, cached) = crate::fetch::fetch_repo(ctx, std::path::Path::new(&state), &r.owner, &r.repo, &sha)?;
                let mut d = d.to_string_lossy().into_owned();
                if !cached {
                    say(&format!("downloaded {}/{}@{}", r.owner, r.repo, &sha[..12.min(sha.len())]));
                }
                if !r.subpath.is_empty() {
                    // against the fetched repository: `owner/repo/../<other sha>@<sha>` would load another commit.
                    // v2 checks the joined directory against its own parent, which always holds.
                    let root = d;
                    d = join2(&root, &r.subpath);
                    if !in_dir(&root, &d) {
                        return Err(format!("{} points outside the repository", r.raw));
                    }
                }
                Ok(ResolvedAction {
                    dir: d,
                    local: false,
                    owner: r.owner.clone(),
                    repo: r.repo.clone(),
                    r#ref: r.reference.clone(),
                    sha,
                    spec: r.raw.clone(),
                })
            }
            _ => Err(format!("{} is not an action reference", r.raw)),
        }
    }

    /// `runAction`: runs a `uses:` step.
    pub(crate) fn run_action(&mut self, n: Label, name: &str, step: &Step, ex: &ExecAction, ev: &Env) {
        let e = self.e.clone();
        self.pr.step_start(&n, name);
        let start = Instant::now();
        let ind = n.indent() + 1;
        let say_pr = self.pr.clone();
        let say = move |s: &str| say_pr.note(ind, s);
        let emit: Emit = {
            let (pr, n) = (self.pr.clone(), n.clone());
            Arc::new(move |l: &str| pr.step_output(&n, l))
        };
        let fail = |jr: &mut JobRun, note: String| {
            emit(&format!("error: {note}"));
            jr.finish_step(&n, step, StepResult::of("failure", note), None, start);
        };
        let skip = |jr: &mut JobRun, why: &str| {
            jr.pr.step_end(&n, "skipped", why, std::time::Duration::ZERO);
            jr.record_step(
                step,
                &StepResult { outcome: "skipped".into(), conclusion: "skipped".into(), note: String::new() },
            );
        };

        let uses = ex.uses.as_ref().map_or("", |u| u.value.as_str());
        let r = UsesRef::parse(uses);
        if r.kind == UsesKind::Invalid {
            return fail(self, format!("invalid uses {}: {}", jactionlint_core::gofmt::go_quote(uses), r.problem));
        }
        if r.kind == UsesKind::ReusableWorkflow {
            return fail(self, "a reusable workflow can only be used as a job (uses: at the job level)".to_string());
        }

        // with:
        let mut inputs: BTreeMap<String, String> = BTreeMap::new();
        for input in ex.inputs.iter().flat_map(|m| m.values()) {
            match self.interp(ev, &input.value.value) {
                Ok(v) => {
                    inputs.insert(lower(&input.name.value), v);
                }
                Err(err) => return fail(self, err),
            }
        }

        if r.kind == UsesKind::Docker {
            let ra = ResolvedAction { spec: r.raw.clone(), ..Default::default() };
            let meta = ActionMeta { using: "docker".into(), image: r.raw.clone(), ..Default::default() };
            let id = format!("__{}", sanitize_name(&r.image));
            let ctx = self.ctx.clone();
            let (res, eff, skip_why) =
                self.run_docker_action(&n, step, &ra, &meta, &inputs, &id, ev, &emit, &say, &ctx);
            if !skip_why.is_empty() {
                return skip(self, &skip_why);
            }
            self.finish_step(&n, step, res, eff, start);
            return;
        }
        let ctx = self.ctx.clone();
        // shims for the actions that a local run replaces
        if r.kind == UsesKind::Action
            && let Some(sh) = crate::shims::shim_for(&e, &r)
            && let Some((res, eff)) = sh(self, &n, step, &inputs, &emit, &say)
        {
            self.finish_step(&n, step, res, eff, start);
            return;
        }

        let ra = match self.resolve_action(&ctx, &r, &say) {
            Ok(ra) => ra,
            Err(err) => return fail(self, err),
        };
        let meta = match load_action_meta(&ra.dir, ra.local.then_some(self.work.as_str())) {
            Ok(m) => m,
            Err(err) => return fail(self, err),
        };
        for (k, d) in &meta.inputs {
            if !inputs.contains_key(k) && d.has_default {
                match self.interp(ev, &d.default) {
                    Ok(dv) => {
                        inputs.insert(k.clone(), dv);
                    }
                    Err(err) => return fail(self, err),
                }
            }
        }

        let mut id = format!("__{}", ra.spec.replace(['/', '@'], "_"));
        if let Some(sid) = step.id.as_ref().filter(|i| !i.value.is_empty()) {
            id = sid.value.clone();
        }

        let meta = Arc::new(meta);
        let (res, eff) = if equal_fold(&meta.using, "composite") {
            let (r, e) = self.run_composite(&n, step, &ra, &meta, &inputs, &id, ev);
            (r, Some(e))
        } else if lower(&meta.using).starts_with("node") {
            let (r, e) = self.run_node(&n, step, &ra, &meta, &inputs, &id, ev, &emit, &say, &ctx);
            (r, Some(e))
        } else if equal_fold(&meta.using, "docker") {
            let (res, eff, skip_why) =
                self.run_docker_action(&n, step, &ra, &meta, &inputs, &id, ev, &emit, &say, &ctx);
            if !skip_why.is_empty() {
                return skip(self, &skip_why);
            }
            (res, eff)
        } else {
            return fail(
                self,
                format!("runs.using {} is not supported", jactionlint_core::gofmt::go_quote(&meta.using)),
            );
        };
        self.finish_step(&n, step, res, eff, start);
    }

    /// `runNode`.
    #[allow(clippy::too_many_arguments)]
    fn run_node(
        &mut self,
        n: &Label,
        step: &Step,
        ra: &ResolvedAction,
        meta: &Arc<ActionMeta>,
        inputs: &BTreeMap<String, String>,
        id: &str,
        ev: &Env,
        emit: &Emit,
        say: &dyn Fn(&str),
        ctx: &Context,
    ) -> (StepResult, Effects) {
        let e = self.e.clone();
        let major = crate::node::major_of(&meta.using).unwrap_or(0);
        let scope = ActionScope { ra: ra.clone(), id: id.to_string() };
        let mut merged = Effects::default();
        let mut state: BTreeMap<String, String> = BTreeMap::new();

        let phase =
            |jr: &JobRun, script: &str, state: &BTreeMap<String, String>, lab: &Label, em: &Emit, cx: &Context| {
                let mut extra = input_env(inputs);
                extra.extend(scope_env(Some(&scope)));
                for (k, v) in state {
                    extra.insert(format!("STATE_{k}"), v.clone());
                }
                let pr = match jr.prepare_env(lab, step, ev, &extra) {
                    Ok(p) => p,
                    Err(err) => return (StepResult::of("failure", err), Effects::default()),
                };
                let mut sayf = |s: &str| say(s);
                let mut version = |bin: &std::path::Path| jr.node_version(&pr, bin, cx);
                let bin = match e.shared.node.ensure(
                    cx,
                    &jr.node_target(),
                    major,
                    &jr.node_search_path(&pr.final_path),
                    &mut version,
                    &mut sayf,
                ) {
                    Ok(b) => b.to_string_lossy().into_owned(),
                    Err(err) => {
                        em(&format!("error: {err}"));
                        return (StepResult::of("failure", err), Effects::default());
                    }
                };
                let file = join2(&ra.dir, script);
                if !in_dir(&ra.dir, &file) {
                    return (StepResult::of("failure", "script outside the action"), Effects::default());
                }
                let extra_read = action_read_grants(ra, true, &jr.step_writable());
                // no step: `cx` carries the deadline of the whole step already, which launch would start afresh
                jr.launch(lab, None, &pr, vec![bin, file], &jr.work, &extra_read, em.clone(), cx)
            };

        let run = |jr: &mut JobRun,
                   script: &str,
                   cond_src: &str,
                   def_cond: &str,
                   lab: &Label,
                   em: &Emit,
                   cx: &Context,
                   state: &mut BTreeMap<String, String>,
                   merged: &mut Effects|
         -> (StepResult, bool) {
            if script.is_empty() {
                return (StepResult::of("success", ""), false);
            }
            let cond = if cond_src.is_empty() { def_cond } else { cond_src };
            // pre-if and post-if default to always(); an explicit one is a normal condition
            if !matches!(jr.step_env().condition(cond), Ok(true)) {
                return (StepResult::of("success", ""), false);
            }
            let (res, eff) = phase(jr, script, state, lab, em, cx);
            for (k, v) in &eff.state {
                state.insert(k.clone(), v.clone());
            }
            jr.apply(&eff);
            eff.report(&jr.e.pr, lab.indent() + 1);
            for (k, v) in &eff.outputs {
                merged.outputs.insert(k.clone(), v.clone());
            }
            if !eff.hint.is_empty() {
                merged.hint = eff.hint.clone();
            }
            (res, true)
        };

        // The timeout-minutes of the step bounds the step as a whole, as for a composite action: the check of the
        // version of node, the pre script and the main script together. v2 starts a new one for pre and for main.
        let timeout = crate::step::step_timeout(step);
        let sctx = if timeout > std::time::Duration::ZERO { ctx.with_timeout(timeout) } else { ctx.clone() };
        let timed_out = |res: StepResult| {
            if timeout > std::time::Duration::ZERO
                && sctx.err() == Some(crate::ctx::CtxError::DeadlineExceeded)
                && !ctx.is_done()
            {
                let note = format!("timed out after {} minutes", eval::format_number(timeout.as_secs_f64() / 60.0));
                return StepResult::of("failure", note);
            }
            res
        };
        if !meta.pre.is_empty() {
            let (res, ran) = run(self, &meta.pre, &meta.pre_if, "always()", n, emit, &sctx, &mut state, &mut merged);
            let res = if ran { timed_out(res) } else { res };
            if ran && res.outcome != "success" {
                return (res, merged);
            }
        }
        if meta.main.is_empty() {
            return (StepResult::of("failure", "the action has no runs.main"), merged);
        }
        let (res, _) = run(self, &meta.main, "", "always()", n, emit, &sctx, &mut state, &mut merged);
        let res = timed_out(res);
        // the post step is scheduled whether or not main succeeded, as the runner does, when main started
        if !meta.post.is_empty() {
            lock(&self.shared).posts.push(PostStep {
                n: Label(format!("post {}", n.0)),
                name: format!("Post {}", action_label(step, ra)),
                step: step.clone(),
                ra: ra.clone(),
                meta: Some(meta.clone()),
                inputs: inputs.clone(),
                state,
                run: None,
            });
        }
        (res, merged)
    }

    /// `runPosts`: runs the post steps of the actions of the job, last first.
    pub(crate) fn run_posts(&mut self) {
        let e = self.e.clone();
        let posts = lock(&self.shared).posts.clone();
        for p in posts.iter().rev() {
            let mut cond = p.meta.as_ref().map_or(String::new(), |m| m.post_if.clone());
            if cond.is_empty() {
                cond = "always()".to_string();
            }
            if !matches!(self.step_env().condition(&cond), Ok(true)) {
                continue;
            }
            if let Some(run) = &p.run {
                self.pr.step_start(&p.n, &p.name);
                let pstart = Instant::now();
                let rctx = if self.ctx.is_done() { Context::background() } else { self.ctx.clone() };
                let (res, eff) = run(&rctx);
                if let Some(eff) = &eff {
                    eff.report(&e.pr, p.n.indent() + 1);
                }
                if res.outcome == "failure" {
                    lock(&self.shared).failed = true;
                }
                self.pr.step_end(&p.n, &res.outcome, &res.note, pstart.elapsed());
                continue;
            }
            let ev = self.step_env();
            self.pr.step_start(&p.n, &p.name);
            let start = Instant::now();
            let run_ctx =
                if self.ctx.is_done() { Context::background().with_timeout(CANCEL_GRACE) } else { self.ctx.clone() };
            let emit: Emit = {
                let (pr, n) = (self.pr.clone(), p.n.clone());
                Arc::new(move |l: &str| pr.step_output(&n, l))
            };
            let scope = ActionScope { ra: p.ra.clone(), id: "post".to_string() };
            let mut extra = input_env(&p.inputs);
            extra.extend(scope_env(Some(&scope)));
            for (k, v) in &p.state {
                extra.insert(format!("STATE_{k}"), v.clone());
            }
            let (mut res, eff) = match self.prepare_env(&p.n, &p.step, &ev, &extra) {
                Err(err) => (StepResult::of("failure", err), None),
                Ok(pr) => {
                    let meta = p.meta.clone().unwrap_or_default();
                    let major = crate::node::major_of(&meta.using).unwrap_or(0);
                    let (npr, ind) = (self.pr.clone(), p.n.indent() + 1);
                    let mut say = |s: &str| npr.note(ind, s);
                    let mut version = |bin: &std::path::Path| self.node_version(&pr, bin, &run_ctx);
                    match e.shared.node.ensure(
                        &run_ctx,
                        &self.node_target(),
                        major,
                        &self.node_search_path(&pr.final_path),
                        &mut version,
                        &mut say,
                    ) {
                        Err(nerr) => (StepResult::of("failure", nerr), None),
                        Ok(bin) => {
                            let (r, eff) = self.launch(
                                &p.n,
                                Some(&p.step),
                                &pr,
                                vec![bin.to_string_lossy().into_owned(), join2(&p.ra.dir, &meta.post)],
                                &self.work,
                                &action_read_grants(&p.ra, false, &[]),
                                emit,
                                &run_ctx,
                            );
                            (r, Some(eff))
                        }
                    }
                }
            };
            if let Some(eff) = &eff {
                self.apply(eff);
                eff.report(&e.pr, p.n.indent() + 1);
            }
            res.conclusion = res.outcome.clone();
            if res.outcome == "failure" {
                lock(&self.shared).failed = true;
            }
            self.pr.step_end(&p.n, &res.outcome, &res.note, start.elapsed());
        }
    }

    /// `runComposite`: runs the steps of a composite action in a scope of their own: `inputs` and `steps` are the
    /// action's.
    #[allow(clippy::too_many_arguments)]
    fn run_composite(
        &mut self,
        n: &Label,
        step: &Step,
        ra: &ResolvedAction,
        meta: &ActionMeta,
        inputs: &BTreeMap<String, String>,
        id: &str,
        ev: &Env,
    ) -> (StepResult, Effects) {
        let mut eff = Effects::default();
        if self.depth >= MAX_COMPOSITE {
            return (StepResult::of("failure", "composite actions are nested too deeply"), eff);
        }
        let mut child = self.clone();
        // The timeout-minutes of the uses step bounds the steps of the action together.
        let timeout = crate::step::step_timeout(step);
        if timeout > std::time::Duration::ZERO {
            child.ctx = self.ctx.with_timeout(timeout);
        }
        child.depth = self.depth + 1;
        child.steps = BTreeMap::new();
        child.step_no = 0;
        child.prefix = n.0.clone();
        child.bg = Default::default();
        child.bg_order = Vec::new();
        child.default_shell.clear();
        child.default_workdir.clear();
        child.action = Some(ActionScope { ra: ra.clone(), id: id.to_string() });
        child.env = Env {
            contexts: self.env.contexts.clone(),
            status: self.env.status.clone(),
            hash_files: self.env.hash_files.clone(),
        };
        child.env.contexts.insert(
            "inputs".into(),
            Value::object(inputs.iter().map(|(k, v)| (k.clone(), Value::String(v.clone()))).collect()),
        );
        child.env.contexts.insert("steps".into(), Value::object(BTreeMap::new()));
        let mut gh = match self.env.contexts.get("github") {
            Some(Value::Object(m)) => (**m).clone(),
            _ => BTreeMap::new(),
        };
        gh.insert("action_path".into(), Value::String(ra.dir.clone()));
        if !ra.local {
            gh.insert("action_repository".into(), Value::String(format!("{}/{}", ra.owner, ra.repo)));
            gh.insert("action_ref".into(), Value::String(ra.r#ref.clone()));
        }
        child.env.contexts.insert("github".into(), Value::object(gh));
        // the env of the uses step is the env of the inner steps
        child.base_env = self.base_env.clone();
        let mut step_env = BTreeMap::new();
        if self.add_env(&mut step_env, step.env.as_ref(), ev).is_ok() {
            child.base_env.extend(step_env);
        }

        let prev_failed = lock(&self.shared).failed;
        for st in &meta.steps {
            child.run_step_entry(st);
        }
        child.join_all();
        let inner_failed = {
            let mut sh = lock(&self.shared);
            let f = sh.failed && !prev_failed;
            sh.failed = prev_failed;
            f
        };

        // outputs: the expressions see the steps and the inputs of the action
        let oenv = child.step_env();
        for (name, expr) in &meta.outputs {
            match child.interp(&oenv, expr) {
                Err(err) => eff.warn(format!("output {name}: {err}")),
                Ok(v) => {
                    eff.outputs.insert(name.clone(), v);
                }
            }
        }
        if timeout > std::time::Duration::ZERO
            && child.ctx.err() == Some(crate::ctx::CtxError::DeadlineExceeded)
            && !self.ctx.is_done()
        {
            let note = format!("timed out after {} minutes", eval::format_number(timeout.as_secs_f64() / 60.0));
            return (StepResult::of("failure", note), eff);
        }
        if inner_failed {
            return (StepResult::of("failure", "a step of the action failed"), eff);
        }
        (StepResult::of("success", ""), eff)
    }
}

/// The base name of the action directory, for messages.
#[allow(dead_code)]
pub(crate) fn action_dir_name(ra: &ResolvedAction) -> String {
    base(&ra.dir)
}

#[cfg(all(test, unix))]
mod tests {
    use std::os::unix::fs::symlink;

    use super::{ResolvedAction, action_read_grants};

    /// The directory of a local action is not granted, even when a step replaced it by a link to a directory outside
    /// the workspace: the sandbox would open the link's target. A downloaded action's directory is granted.
    #[test]
    fn local_action_dirs_are_not_granted() {
        let root = std::env::temp_dir().join(format!("jactionlint-grants-{}", crate::fetch::random_suffix()));
        let (outside, work) = (root.join("home"), root.join("run/work"));
        std::fs::create_dir_all(&outside).unwrap();
        std::fs::create_dir_all(work.join(".github/actions")).unwrap();
        std::fs::write(outside.join("package.json"), "{}").unwrap();
        let link = work.join(".github/actions/evil");
        symlink(&outside, &link).unwrap();
        let s = |p: &std::path::Path| p.to_str().unwrap().to_string();
        let writable = [s(&work)];

        let local = ResolvedAction { dir: s(&link), local: true, ..Default::default() };
        assert!(action_read_grants(&local, true, &writable).is_empty());
        assert!(action_read_grants(&local, false, &[]).is_empty());

        let cached = root.join("cache/actions/o/r/sha");
        std::fs::create_dir_all(&cached).unwrap();
        let remote = ResolvedAction { dir: s(&cached), local: false, ..Default::default() };
        assert_eq!(action_read_grants(&remote, false, &[]), [s(&cached)]);
        assert_eq!(action_read_grants(&remote, true, &writable)[0], s(&cached));
        std::fs::remove_dir_all(&root).unwrap();
    }

    /// A named pipe that an earlier step put in the place of the action.yml of a local action is not read: the read
    /// would block the runner for ever, as no one writes to it. The action.yaml beside it is used instead, as for a
    /// missing file, and a directory with nothing else has no metadata.
    #[test]
    fn load_action_meta_refuses_a_named_pipe() {
        let t = crate::fetch::tests::TempDir::new();
        let fifo = std::ffi::CString::new(t.0.join("action.yml").to_str().unwrap()).unwrap();
        // SAFETY: a valid C string
        assert_eq!(unsafe { libc::mkfifo(fifo.as_ptr(), 0o600) }, 0);
        let d = t.0.to_str().unwrap().to_string();
        let load = move || {
            let (tx, rx) = std::sync::mpsc::channel();
            let d = d.clone();
            std::thread::spawn(move || tx.send(super::load_action_meta(&d, None).map(|m| m.using)));
            rx.recv_timeout(std::time::Duration::from_secs(10)).expect("the read of action.yml blocked on a named pipe")
        };
        let err = load().unwrap_err();
        assert!(err.ends_with("has no action.yml or action.yaml"), "{err}");
        std::fs::write(t.0.join("action.yaml"), "runs:\n  using: node20\n  main: index.js\n").unwrap();
        assert_eq!(load(), Ok("node20".to_string()));
    }

    /// The action.yml of a local action that is a link out of the workspace, to a private file of this machine, is
    /// not read; one that stays in the workspace is. A file that is a YAML string, which is what a private key reads
    /// as, gives an error that names its type and not its text.
    #[test]
    fn load_action_meta_stays_in_the_workspace() {
        let t = crate::fetch::tests::TempDir::new();
        let (work, act) = (t.0.join("work"), t.0.join("work/act"));
        std::fs::create_dir_all(act.join("inner")).unwrap();
        std::fs::write(t.0.join("id_rsa"), "SECRET-private-key-material\n").unwrap();
        symlink(t.0.join("id_rsa"), act.join("action.yml")).unwrap();
        let s = |p: &std::path::Path| p.to_str().unwrap().to_string();
        let w = s(&work);
        let err = super::load_action_meta(&s(&act), Some(&w)).unwrap_err();
        assert!(err.contains("resolves outside the workspace"), "{err}");
        assert!(!err.contains("SECRET"), "{err}");
        // a relative link that climbs out is refused as well
        std::fs::remove_file(act.join("action.yml")).unwrap();
        symlink("../../id_rsa", act.join("action.yml")).unwrap();
        let err = super::load_action_meta(&s(&act), Some(&w)).unwrap_err();
        assert!(err.contains("resolves outside the workspace") && !err.contains("SECRET"), "{err}");
        // a link that stays in the workspace is followed
        std::fs::remove_file(act.join("action.yml")).unwrap();
        std::fs::write(act.join("inner/real.yml"), "runs:\n  using: node20\n  main: index.js\n").unwrap();
        symlink("inner/real.yml", act.join("action.yml")).unwrap();
        assert_eq!(super::load_action_meta(&s(&act), Some(&w)).map(|m| m.using), Ok("node20".to_string()));
        // the error of a file that is a string does not hold its text
        std::fs::remove_file(act.join("action.yml")).unwrap();
        std::fs::write(act.join("action.yml"), "SECRET-private-key-material\n").unwrap();
        let err = super::load_action_meta(&s(&act), Some(&w)).unwrap_err();
        assert!(err.contains("cannot unmarshal !!str into runner.rawAction"), "{err}");
        assert!(!err.contains("SECRET"), "{err}");
    }
}
