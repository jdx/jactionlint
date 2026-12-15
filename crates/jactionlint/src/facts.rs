//! The port of facts.go: the facts of the workflows and the actions of a repository (`--export-facts`).
//!
//! The document says what a file declares and what the call graph of the repository knows. It does not say what a
//! run does: a fact that depends on the run is "unknown", never a guess. The facts are not findings, so the
//! configuration, the profile and the ignores do not change them. The types of the document are in
//! [`jactionlint_data::facts`]; this module builds them from the syntax tree.

use std::collections::BTreeMap;
use std::sync::{Arc, LazyLock};

use indexmap::IndexMap;
use jactionlint_config::gopath;
use jactionlint_config::uses::{UsesKind, UsesRef};
use jactionlint_core::gofmt::go_quote;
use jactionlint_data::facts::{
    ActionCalledByFacts, ActionCallerFacts, ActionFacts, CallFacts, CalledByFacts, ConcurrencyFacts,
    EffectivePermissions, EventFacts, FACTS_VERSION, Facts, InputFact, JobFacts, JobUsesFacts, Location, NumberFact,
    PermissionFacts, StepFacts, StringFact, UsesFacts, WorkflowFacts,
};
use jactionlint_workflow::ast::{
    Concurrency, Event, Exec, Input, Job, Permissions, Pos, Step, Str, WebhookEventFilter, is_expr_assigned, walk_steps,
};
use jactionlint_workflow::graph::{CallGraph, GraphNode};
use regex::Regex;

use crate::linter::{LintError, Linter};
use crate::project::{Project, abs_path};

/// `locationOf`: the position, or `None` when it is unknown.
fn location_of(p: Pos) -> Option<Location> {
    (p.line > 0).then_some(Location { line: p.line, column: p.col })
}

/// `stringFact`.
fn string_fact(s: Option<&Str>) -> Option<StringFact> {
    let s = s?;
    Some(StringFact { value: s.value.clone(), dynamic: s.contains_expression(), location: location_of(s.pos) })
}

/// `stringValues`.
fn string_values(ss: Option<&Vec<Str>>) -> Vec<String> {
    ss.into_iter().flatten().map(|s| s.value.clone()).collect()
}

/// `permissionFacts`.
fn permission_facts(p: Option<&Permissions>) -> PermissionFacts {
    let Some(p) = p else { return PermissionFacts::default() };
    let mut scopes = crate::linter::context::permission_map(Some(p)).unwrap_or_default();
    for v in scopes.values_mut() {
        if !matches!(v.as_str(), "read" | "write" | "none" | "unknown") {
            // GitHub rejects the file (invalid-permissions), so what the token has is not known
            *v = "unknown".to_string();
        }
    }
    PermissionFacts { declared: true, scopes, location: location_of(p.pos) }
}

/// `effectiveFacts`.
fn effective_facts(w: &PermissionFacts, j: &PermissionFacts) -> EffectivePermissions {
    if j.declared {
        EffectivePermissions { source: "job".to_string(), scopes: j.scopes.clone() }
    } else if w.declared {
        EffectivePermissions { source: "workflow".to_string(), scopes: w.scopes.clone() }
    } else {
        EffectivePermissions { source: "repository-setting".to_string(), scopes: BTreeMap::new() }
    }
}

/// `concurrencyFacts`.
fn concurrency_facts(c: Option<&Concurrency>) -> Option<ConcurrencyFacts> {
    let c = c?;
    let mut f = ConcurrencyFacts {
        form: "mapping".to_string(),
        group: string_fact(c.group.as_ref()),
        cancel_in_progress: "unset".to_string(),
        queue: String::new(),
        location: location_of(c.pos),
    };
    if c.expression.is_some() {
        f.form = "expression".to_string();
        f.cancel_in_progress = "unknown".to_string();
    } else if c.bare {
        f.form = "group".to_string();
    }
    if let Some(cip) = &c.cancel_in_progress {
        f.cancel_in_progress = if cip.expression.is_some() {
            "unknown"
        } else if cip.value {
            "true"
        } else {
            "false"
        }
        .to_string();
    }
    if let Some(q) = &c.queue {
        f.queue = q.value.clone();
    }
    Some(f)
}

/// `eventFacts`.
fn event_facts(e: &Event) -> EventFacts {
    let mut f = EventFacts { name: e.event_name().to_string(), ..Default::default() };
    match e {
        Event::Webhook(ev) => {
            f.location = location_of(ev.pos);
            f.types = string_values(ev.types.as_ref());
            let filters: [&Option<WebhookEventFilter>; 6] =
                [&ev.branches, &ev.branches_ignore, &ev.tags, &ev.tags_ignore, &ev.paths, &ev.paths_ignore];
            for flt in filters.into_iter().flatten() {
                f.filters.insert(flt.name.value.clone(), string_values(Some(&flt.values)));
            }
            if ev.workflows.as_ref().is_some_and(|w| !w.is_empty()) {
                f.filters.insert("workflows".to_string(), string_values(ev.workflows.as_ref()));
            }
        }
        Event::Schedule(ev) => {
            f.location = location_of(ev.pos);
            f.schedules = ev.schedules.iter().filter_map(|s| s.cron.as_ref().map(|c| c.value.clone())).collect();
        }
        Event::WorkflowDispatch(ev) => {
            f.location = location_of(ev.pos);
            f.inputs = ev.inputs.iter().flat_map(IndexMap::keys).cloned().collect();
            f.inputs.sort();
        }
        Event::RepositoryDispatch(ev) => {
            f.location = location_of(ev.pos);
            f.types = string_values(ev.types.as_ref());
        }
        Event::ImageVersion(ev) => {
            f.location = location_of(ev.pos);
            f.types = string_values(ev.types.as_ref());
            for (key, vals) in [("names", &ev.names), ("versions", &ev.versions)] {
                if vals.as_ref().is_some_and(|v| !v.is_empty()) {
                    f.filters.insert(key.to_string(), string_values(vals.as_ref()));
                }
            }
        }
        Event::WorkflowCall(ev) => {
            f.location = location_of(ev.pos);
            f.inputs = ev.inputs.iter().flatten().map(|i| i.name.value.clone()).collect();
        }
    }
    f
}

/// `eventNames`: the names of the events without workflow_call, sorted and without duplicates.
fn event_names<'a>(evs: impl IntoIterator<Item = &'a Event>) -> Vec<String> {
    let mut ret: Vec<String> = Vec::new();
    for e in evs {
        let n = e.event_name();
        if !n.is_empty() && n != "workflow_call" && !ret.iter().any(|r| r == n) {
            ret.push(n.to_string());
        }
    }
    ret.sort();
    ret
}

/// The name of a `UsesKind` (`UsesKind.String`).
fn uses_kind_str(k: UsesKind) -> &'static str {
    match k {
        UsesKind::Action => "action",
        UsesKind::ReusableWorkflow => "reusable-workflow",
        UsesKind::Docker => "docker",
        UsesKind::Local => "local",
        UsesKind::Invalid => "invalid",
    }
}

fn is_hex(s: &str) -> bool {
    s.bytes().all(|c| c.is_ascii_hexdigit())
}

/// `isSHA256Digest`.
fn is_sha256_digest(d: &str) -> bool {
    d.to_ascii_lowercase().strip_prefix("sha256:").is_some_and(|h| h.len() == 64 && is_hex(h))
}

/// `semverTagRegex`.
static SEMVER_TAG: LazyLock<Regex> =
    LazyLock::new(|| Regex::new(r"^v?[0-9]+(\.[0-9]+){0,2}([-+][0-9A-Za-z.+-]+)?$").unwrap());

/// `classifyRef` with `RefKind.String`: the kind of the ref of a repository `uses:` value.
fn classify_ref(r: &str, has: bool, dynamic: bool) -> &'static str {
    if !has {
        "none"
    } else if dynamic {
        "other-tag-or-branch"
    } else if (r.len() == 40 || r.len() == 64) && is_hex(r) {
        "full-sha"
    } else if r.len() >= 7 && r.len() < 40 && is_hex(r) {
        "short-sha"
    } else if SEMVER_TAG.is_match(r) {
        "semver-tag"
    } else {
        "other-tag-or-branch"
    }
}

/// `usesFacts`.
fn uses_facts(raw: &str) -> UsesFacts {
    let u = UsesRef::parse(raw);
    let dynamic = raw.contains("${{");
    let mut f =
        UsesFacts { raw: raw.to_string(), kind: uses_kind_str(u.kind).to_string(), dynamic, ..Default::default() };
    match u.kind {
        UsesKind::Action | UsesKind::ReusableWorkflow => {
            f.repository = format!("{}/{}", u.owner, u.repo);
            f.ref_kind = classify_ref(&u.reference, u.has_ref, dynamic).to_string();
            f.git_ref = u.reference;
        }
        UsesKind::Local => f.path = u.path,
        UsesKind::Docker => {
            // The digest is what follows the first '@' of the image (`parseDocker`)
            let rest = raw.strip_prefix("docker://").unwrap_or_default();
            let digest = rest.split_once('@').map(|(_, d)| d).unwrap_or_default();
            f.ref_kind = if is_sha256_digest(digest) { "digest" } else { "none" }.to_string();
            f.git_ref = digest.to_string();
        }
        UsesKind::Invalid => {}
    }
    f
}

/// `inputFacts`: the inputs of `with:`, sorted by name.
fn input_facts(m: Option<&IndexMap<String, Input>>) -> Vec<InputFact> {
    let mut ret: Vec<InputFact> = m
        .into_iter()
        .flatten()
        .map(|(_, i)| InputFact {
            name: i.name.value.clone(),
            value: i.value.value.clone(),
            dynamic: i.value.contains_expression(),
            location: location_of(i.value.pos),
        })
        .collect();
    ret.sort_by(|a, b| a.name.cmp(&b.name));
    ret
}

/// The white space of `strings.TrimSpace` in Go (`unicode.IsSpace`).
fn go_trim_space(s: &str) -> &str {
    s.trim_matches(|c: char| {
        matches!(c, '\t' | '\n' | '\u{0b}' | '\u{0c}' | '\r' | ' ' | '\u{85}' | '\u{a0}')
            || (c > '\u{ff}' && c.is_whitespace())
    })
}

/// `ifFact`: the condition without `${{ }}`.
fn if_fact(s: Option<&Str>) -> Option<String> {
    let mut v = go_trim_space(&s?.value);
    if is_expr_assigned(v) {
        let inner = v.strip_prefix("${{").unwrap_or(v);
        v = go_trim_space(inner.strip_suffix("}}").unwrap_or(inner));
    }
    Some(v.to_string())
}

/// `stepFacts`: the steps, with those of a `parallel:` group after the group.
fn step_facts(steps: Option<&Vec<Step>>) -> Vec<StepFacts> {
    let mut ret: Vec<StepFacts> = Vec::new();
    walk_steps(steps.map(Vec::as_slice).unwrap_or_default(), &mut |s: &Step| {
        let mut f = StepFacts {
            index: ret.len(),
            location: location_of(s.pos),
            if_cond: if_fact(s.if_.as_ref()),
            name: string_fact(s.name.as_ref()),
            id: s.id.as_ref().map(|i| i.value.clone()).unwrap_or_default(),
            ..Default::default()
        };
        match &s.exec {
            Some(Exec::Run(e)) => {
                f.kind = "run".to_string();
                f.shell = string_fact(e.shell.as_ref());
            }
            Some(Exec::Action(e)) => {
                f.kind = "action".to_string();
                f.uses = e.uses.as_ref().map(|u| uses_facts(&u.value));
                f.inputs = input_facts(e.inputs.as_ref());
                f.inputs_dynamic = e.inputs_unknown();
            }
            Some(Exec::Parallel(_)) => f.kind = "parallel".to_string(),
            _ => {}
        }
        ret.push(f);
    });
    ret
}

/// `jobFacts`.
fn job_facts(j: &Job, wf: &PermissionFacts) -> JobFacts {
    let mut f = JobFacts {
        id: j.id.value.clone(),
        location: location_of(j.pos),
        name: string_fact(j.name.as_ref()),
        permissions: permission_facts(j.permissions.as_ref()),
        concurrency: concurrency_facts(j.concurrency.as_ref()),
        cache_mode: string_fact(j.cache_mode.as_ref()),
        if_cond: if_fact(j.if_.as_ref()),
        steps: step_facts(j.steps.as_ref()),
        needs: string_values(j.needs.as_ref()),
        ..Default::default()
    };
    f.effective_permissions = effective_facts(wf, &f.permissions);
    if let Some(env) = &j.environment {
        f.environment = match &env.expression {
            Some(e) => string_fact(Some(e)),
            None => string_fact(env.name.as_ref()),
        };
    }
    if let Some(t) = &j.timeout_minutes {
        let mut n = NumberFact { location: location_of(t.pos), ..Default::default() };
        match &t.expression {
            Some(e) => {
                n.dynamic = true;
                n.expression = e.value.clone();
            }
            None => n.value = t.value,
        }
        f.timeout_minutes = Some(n);
    }
    if let Some(r) = &j.runs_on {
        if r.labels_expr.is_some() {
            f.runs_on_dynamic = true;
        } else {
            for l in r.labels.iter().flatten() {
                if l.contains_expression() {
                    f.runs_on_dynamic = true;
                }
                f.runs_on.push(l.value.clone());
            }
        }
    }
    if let Some(wc) = &j.workflow_call
        && let Some(uses) = &wc.uses
    {
        let mut u = JobUsesFacts {
            uses: uses_facts(&uses.value),
            secrets_inherit: wc.inherit_secrets,
            secrets: wc.secrets.iter().flatten().map(|(_, s)| s.name.value.clone()).collect(),
            inputs: wc
                .inputs
                .iter()
                .flatten()
                .map(|(_, i)| InputFact {
                    name: i.name.value.clone(),
                    value: i.value.value.clone(),
                    dynamic: i.value.contains_expression(),
                    location: location_of(i.value.pos),
                })
                .collect(),
        };
        u.inputs.sort_by(|a, b| a.name.cmp(&b.name));
        u.secrets.sort();
        f.uses = Some(u);
    }
    f
}

/// `calledByFacts`: who calls the reusable workflow at the path, relative to the root with "/".
fn called_by_facts(g: &CallGraph, rel: &str) -> CalledByFacts {
    let ce = g.caller_events_of(rel);
    CalledByFacts {
        callers: g.callers(&GraphNode::workflow(rel)).iter().map(|n| n.path.clone()).collect(),
        events: event_names(&ce.events),
        known: ce.known,
    }
}

/// `workflowFacts`.
fn workflow_facts(path: &str, src: &[u8], graph: Option<&CallGraph>, calls: &mut Vec<CallFacts>) -> WorkflowFacts {
    let mut f = WorkflowFacts { path: path.to_string(), ..Default::default() };
    let Ok(text) = jactionlint_yaml::decode_first_document(src) else { return f };
    let (Some(w), errs) = jactionlint_workflow::parse(&text) else { return f };
    f.parsed = true;
    f.syntax_errors = errs.len();
    f.name = string_fact(w.name.as_ref());
    f.events = w.on.iter().flatten().map(event_facts).collect();
    f.callable = w.find_workflow_call_event().is_some();
    f.permissions = permission_facts(w.permissions.as_ref());
    f.concurrency = concurrency_facts(w.concurrency.as_ref());
    f.cache_mode = string_fact(w.cache_mode.as_ref());
    if f.callable
        && let Some(g) = graph
    {
        f.called_by = Some(called_by_facts(g, path));
    }
    let mut jobs: Vec<(&String, &Job)> = w.jobs.iter().flatten().collect();
    jobs.sort_by(|(ia, a), (ib, b)| if a.pos.line != b.pos.line { a.pos.line.cmp(&b.pos.line) } else { ia.cmp(ib) });
    let events = event_names(w.on.iter().flatten());
    for (_, j) in jobs {
        let jf = job_facts(j, &f.permissions);
        let eff = &jf.effective_permissions;
        if let Some(u) = &jf.uses
            && u.uses.kind == "local"
        {
            calls.push(CallFacts {
                kind: "reusable-workflow".to_string(),
                from: path.to_string(),
                job: jf.id.clone(),
                step: None,
                location: jf.location,
                to: u.uses.path.strip_prefix("./").unwrap_or(&u.uses.path).to_string(),
                permissions: Some(eff.clone()),
                events: events.clone(),
            });
        }
        for s in &jf.steps {
            if let Some(u) = &s.uses
                && u.kind == "local"
            {
                calls.push(CallFacts {
                    kind: "action".to_string(),
                    from: path.to_string(),
                    job: jf.id.clone(),
                    step: Some(s.index),
                    location: s.location,
                    to: u.path.strip_prefix("./").unwrap_or(&u.path).to_string(),
                    permissions: Some(eff.clone()),
                    events: events.clone(),
                });
            }
        }
        f.jobs.push(jf);
    }
    f
}

/// `actionFacts`.
fn action_facts(file: &str, src: &[u8], graph: Option<&CallGraph>) -> ActionFacts {
    let mut f = ActionFacts { path: file.to_string(), ..Default::default() };
    let Ok(text) = jactionlint_yaml::decode_first_document(src) else { return f };
    let (Some(w), errs) = jactionlint_workflow::parse_action(&text) else { return f };
    let Some(a) = &w.action else { return f };
    f.parsed = true;
    f.syntax_errors = errs.len();
    f.name = string_fact(a.name.as_ref());
    if let Some(u) = a.runs.as_ref().and_then(|r| r.using.as_ref()) {
        f.using = u.value.clone();
    }
    f.inputs = a.inputs.iter().map(|i| i.id.value.clone()).collect();
    if let Some(runs) = &a.runs
        && runs.is_composite()
    {
        f.steps = step_facts(runs.steps.as_ref());
    }
    if let Some(g) = graph {
        let callers = g.callers_of(&gopath::slash_dir(file)); // the directory of the action file
        f.called_by = Some(ActionCalledByFacts {
            known: callers.known(),
            callers: callers
                .callers
                .iter()
                .map(|c| ActionCallerFacts {
                    workflow: c.workflow.clone(),
                    via: c.via.clone(),
                    events: event_names(&c.events),
                    inputs: c.calls.iter().flat_map(|call| input_facts(call.inputs.as_ref())).collect(),
                })
                .collect(),
        });
    }
    f
}

impl Linter {
    /// `ExportFacts`: reads the workflows and actions of the files, or of the repository when there are none, and
    /// returns their facts. The files of the repository that are neither a workflow nor an action.yml (Dependabot
    /// configuration, the Actions lock file) are skipped. Nothing is checked and nothing is written. The project may
    /// be `None`, and then it is found from the first file.
    pub fn export_facts(&self, files: &[String], project: Option<Arc<Project>>) -> Result<Facts, LintError> {
        let (files, mut project) = if files.is_empty() {
            let (f, p) = self.repository_files(self.cwd())?;
            (f, Some(p))
        } else {
            (files.to_vec(), project)
        };
        if project.is_none()
            && let Some(first) = files.first()
        {
            project = self.project_at(first)?;
        }
        let cell = project.as_ref().map(|p| self.call_graph_of(p));
        let graph = cell.as_ref().and_then(|c| c.get());
        let root = project.as_ref().map(|p| p.root_dir()).unwrap_or(self.cwd());
        let root_abs = abs_path(root);
        // The file is read against the working directory of the process, so its path is too. v2 resolves it against
        // the working directory of the linter, which is another one when a library call sets it
        let rel = |p: &str| -> String {
            let abs = abs_path(p);
            match gopath::rel_slash(&root_abs, &abs) {
                Some(r) if !r.starts_with("..") => r,
                _ => gopath::to_slash(p),
            }
        };

        let mut facts = Facts {
            version: FACTS_VERSION,
            tool: "jactionlint".to_string(),
            tool_version: crate::VERSION.to_string(),
            ..Default::default()
        };
        for f in &files {
            if self.is_dependabot_file(f) || self.is_actions_lock_file(f) {
                continue;
            }
            let src = gopath::read_file(f)
                .map_err(|(_, msg)| LintError::new(format!("could not read {}: {msg}", go_quote(f))))?;
            let path = rel(f);
            if self.is_action_file(f) {
                facts.actions.push(action_facts(&path, &src, graph));
                continue;
            }
            let wf = workflow_facts(&path, &src, graph, &mut facts.calls);
            facts.workflows.push(wf);
        }
        facts.workflows.sort_by(|a, b| a.path.cmp(&b.path));
        facts.actions.sort_by(|a, b| a.path.cmp(&b.path));
        let step_index = |c: &CallFacts| c.step.map_or(-1, |s| s as i64);
        facts.calls.sort_by(|a, b| {
            a.from.cmp(&b.from).then_with(|| a.job.cmp(&b.job)).then_with(|| step_index(a).cmp(&step_index(b)))
        });
        Ok(facts)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::linter::LinterOptions;
    use crate::output::Output;

    const MANIFEST_DIR: &str = env!("CARGO_MANIFEST_DIR");

    /// The root of the repository, built with the separators of the platform and without `..`.
    fn root() -> String {
        let dir = std::path::Path::new(MANIFEST_DIR);
        dir.parent().and_then(std::path::Path::parent).unwrap().to_string_lossy().into_owned()
    }

    /// `base` and the `/`-separated `rel`, with the separators of the platform.
    fn join(base: &str, rel: &str) -> String {
        rel.split('/').fold(std::path::PathBuf::from(base), |p, c| p.join(c)).to_string_lossy().into_owned()
    }

    fn facts_repo() -> String {
        join(&root(), "testdata/facts/repo")
    }

    fn linter(dir: &str) -> Linter {
        let opts = LinterOptions { working_dir: dir.to_string(), ..Default::default() };
        Linter::new(Output::discard(), Output::discard(), opts).unwrap()
    }

    fn glob_files(dir: &str, suffix: &str) -> Vec<String> {
        let mut ret: Vec<String> = std::fs::read_dir(dir)
            .unwrap()
            .map(|e| e.unwrap().path().to_string_lossy().into_owned())
            .filter(|p| p.ends_with(suffix))
            .collect();
        ret.sort();
        ret
    }

    /// `exportTestFacts`.
    fn export_test_facts() -> Facts {
        let repo = facts_repo();
        let mut files = glob_files(&join(&repo, ".github/workflows"), ".yaml");
        let actions = join(&repo, ".github/actions");
        let mut dirs: Vec<String> =
            std::fs::read_dir(&actions).unwrap().map(|e| e.unwrap().path().to_string_lossy().into_owned()).collect();
        dirs.sort();
        for d in dirs {
            let f = join(&d, "action.yml");
            if std::path::Path::new(&f).is_file() {
                files.push(f);
            }
        }
        let mut f = linter(&repo).export_facts(&files, Some(Arc::new(Project::with_config(&repo, None)))).unwrap();
        f.tool_version = "test".to_string();
        f
    }

    /// A copy of testdata/facts/repo with a `.git` directory, so that it is a repository (`copyFactsRepo`).
    fn copy_facts_repo(name: &str) -> String {
        let dst = std::env::temp_dir().join(format!("jactionlint-facts-{name}-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dst);
        std::fs::create_dir_all(dst.join(".git")).unwrap();
        fn copy(src: &std::path::Path, dst: &std::path::Path) {
            for e in std::fs::read_dir(src).unwrap() {
                let e = e.unwrap();
                let to = dst.join(e.file_name());
                if e.file_type().unwrap().is_dir() {
                    std::fs::create_dir_all(&to).unwrap();
                    copy(&e.path(), &to);
                } else {
                    std::fs::copy(e.path(), to).unwrap();
                }
            }
        }
        copy(std::path::Path::new(&facts_repo()), &dst);
        dst.to_string_lossy().into_owned()
    }

    fn workflow<'a>(f: &'a Facts, path: &str) -> &'a WorkflowFacts {
        f.workflows.iter().find(|w| w.path == path).unwrap_or_else(|| panic!("no workflow {path} in the facts"))
    }

    /// `TestExportFactsGolden`: the document is the one of v2, testdata/facts/expected.json.
    #[test]
    fn export_facts_golden() {
        let want = std::fs::read_to_string(join(&root(), "testdata/facts/expected.json")).unwrap();
        assert_eq!(export_test_facts().marshal(), want.replace("\r\n", "\n"));
    }

    /// A filter without values is `null`, as v2 writes the nil slice of its values (a known difference of step 7).
    #[test]
    fn empty_filter_is_null() {
        let repo = copy_facts_repo("empty-filter");
        let path = join(&repo, ".github/workflows/filters.yaml");
        std::fs::write(&path, "on:\n  push:\n    branches: []\n    tags-ignore: [v0]\njobs:\n  j:\n    runs-on: ubuntu-latest\n    steps:\n      - run: echo\n").unwrap();
        let f = linter(&repo).export_facts(&[path], Some(Arc::new(Project::with_config(&repo, None)))).unwrap();
        let _ = std::fs::remove_dir_all(&repo);
        let out = f.marshal();
        assert!(out.contains("\"filters\": {\n            \"branches\": null,\n            \"tags-ignore\": [\n              \"v0\"\n            ]\n          }"), "{out}");
        let back: Facts = serde_json::from_str(&out).unwrap();
        assert_eq!(back.workflows[0].events[0].filters["branches"], Vec::<String>::new());
    }

    /// `TestExportFactsUnknownsAreExplicit`.
    #[test]
    fn unknowns_are_explicit() {
        let f = export_test_facts();
        let ci = workflow(&f, ".github/workflows/ci.yaml");
        let c = ci.concurrency.as_ref().unwrap();
        assert_eq!(c.form, "mapping");
        assert!(c.group.as_ref().unwrap().dynamic);
        assert_eq!(c.cancel_in_progress, "unknown");
        let (test, release) = (&ci.jobs[0], &ci.jobs[1]);
        assert!(test.runs_on_dynamic && test.timeout_minutes.as_ref().unwrap().dynamic);
        assert_eq!(test.effective_permissions.source, "workflow");
        assert_eq!(test.effective_permissions.scopes["contents"], "read");
        assert_eq!(release.effective_permissions.source, "job");
        assert_eq!(release.effective_permissions.scopes["contents"], "write");
        assert!(release.uses.as_ref().unwrap().secrets_inherit);

        let rel = workflow(&f, ".github/workflows/release.yaml");
        assert!(!rel.permissions.declared);
        assert_eq!(rel.jobs[0].effective_permissions.source, "repository-setting");
        assert!(rel.jobs[0].effective_permissions.scopes.is_empty());
        let cb = rel.called_by.as_ref().unwrap();
        assert!(cb.known);
        assert_eq!(cb.events, ["pull_request", "push"]);
        assert_eq!(cb.callers, [".github/workflows/ci.yaml"]);
        assert_eq!(rel.jobs[0].steps[0].uses.as_ref().unwrap().ref_kind, "full-sha");

        let orphan = workflow(&f, ".github/workflows/orphan.yaml");
        let cb = orphan.called_by.as_ref().unwrap();
        assert!(!cb.known && cb.callers.is_empty());

        let b = workflow(&f, ".github/workflows/broken.yaml");
        assert!(!b.parsed && b.jobs.is_empty());

        assert_eq!(f.actions.len(), 1);
        let acb = f.actions[0].called_by.as_ref().unwrap();
        assert!(acb.known);
        let caller = acb.callers.last().unwrap();
        assert_eq!(caller.events, ["pull_request", "push"]);
        let input = |n: &str| caller.inputs.iter().find(|i| i.name == n).unwrap().dynamic;
        assert!(input("cache"), "the cache input the workflow passes is an expression");
        assert!(!input("version"), "the version input is a literal");

        let edges: Vec<String> = f
            .calls
            .iter()
            .map(|c| format!("{} {} {} -> {} {}", c.kind, c.from, c.job, c.to, c.permissions.as_ref().unwrap().source))
            .collect();
        assert_eq!(
            edges,
            [
                "reusable-workflow .github/workflows/ci.yaml release -> .github/workflows/release.yaml job",
                "action .github/workflows/ci.yaml test -> .github/actions/setup workflow",
            ]
        );
    }

    /// `TestExportFactsRepository`: without files the facts are those of the repository, without the Dependabot file.
    #[test]
    fn export_repository() {
        let repo = copy_facts_repo("repository");
        std::fs::write(join(&repo, ".github/dependabot.yml"), "version: 2\nupdates: []\n").unwrap();
        let f = linter(&repo).export_facts(&[], None).unwrap();
        let paths: Vec<&str> = f.workflows.iter().map(|w| w.path.as_str()).collect();
        assert_eq!(
            paths,
            [
                ".github/workflows/broken.yaml",
                ".github/workflows/ci.yaml",
                ".github/workflows/orphan.yaml",
                ".github/workflows/release.yaml"
            ]
        );
        assert_eq!(f.actions.len(), 1);
        assert_eq!(f.actions[0].path, ".github/actions/setup/action.yml");
        assert!(!std::path::Path::new(&join(&repo, ".github/jactionlint-baseline.json")).exists());

        // One file asked for: the callers come from the whole repository (`TestExportFactsCommand`)
        let f = linter(&repo).export_facts(&[join(&repo, ".github/workflows/release.yaml")], None).unwrap();
        assert_eq!(f.workflows.len(), 1);
        assert_eq!(f.workflows[0].path, ".github/workflows/release.yaml");
        let cb = f.workflows[0].called_by.as_ref().unwrap();
        assert!(cb.known && !cb.events.is_empty());
        let _ = std::fs::remove_dir_all(&repo);
    }

    /// `TestExportFactsInvalidPermissionIsUnknown`.
    #[test]
    fn invalid_permission_is_unknown() {
        let repo = copy_facts_repo("permissions");
        let file = join(&repo, ".github/workflows/bad.yaml");
        let src = "on: push\npermissions:\n  contents: Write\n  issues: ${{ vars.LEVEL }}\n  checks: read\njobs:\n  a:\n    runs-on: ubuntu-latest\n    steps:\n      - run: echo\n";
        std::fs::write(&file, src).unwrap();
        let f = linter(&repo).export_facts(&[file], None).unwrap();
        let want: BTreeMap<String, String> = [("contents", "unknown"), ("issues", "unknown"), ("checks", "read")]
            .map(|(k, v)| (k.into(), v.into()))
            .into();
        assert_eq!(f.workflows[0].permissions.scopes, want);
        let _ = std::fs::remove_dir_all(&repo);
    }

    /// `TestExportFactsIgnoresTheConfiguration`.
    #[test]
    fn ignores_the_configuration() {
        let repo = facts_repo();
        let cfg = jactionlint_config::parse_config(b"profile: correctness\n").unwrap();
        let opts = LinterOptions { working_dir: repo.clone(), config: Some(cfg), ..Default::default() };
        let l = Linter::new(Output::discard(), Output::discard(), opts).unwrap();
        let f = l
            .export_facts(
                &[join(&repo, ".github/workflows/ci.yaml")],
                Some(Arc::new(Project::with_config(&repo, None))),
            )
            .unwrap();
        assert_eq!(f.workflows.len(), 1);
        assert_eq!(f.workflows[0].jobs.len(), 2);
    }

    /// `TestEveryEventTypeHasFacts`, for the event types the parser makes.
    #[test]
    fn every_event_type_has_facts() {
        let src = "on:\n  push:\n    branches: [main]\n  schedule:\n    - cron: '0 0 * * *'\n  workflow_dispatch:\n    inputs:\n      B: {}\n      a: {}\n  repository_dispatch:\n    types: [x]\n  workflow_call:\n    inputs:\n      z:\n        type: string\n  image_version:\n    types: [ready]\n    names: [ubuntu]\n    versions: ['1.*']\njobs:\n  a:\n    runs-on: ubuntu-latest\n    steps:\n      - run: echo\n";
        let w = jactionlint_workflow::parse(src).0.unwrap();
        let evs: Vec<EventFacts> = w.on.iter().flatten().map(event_facts).collect();
        assert_eq!(evs.len(), 6);
        for e in &evs {
            assert!(e.location.is_some(), "{} has no location", e.name);
        }
        assert_eq!(evs[0].filters["branches"], ["main"]);
        assert_eq!(evs[1].schedules, ["0 0 * * *"]);
        assert_eq!(evs[2].inputs, ["a", "b"]);
        assert_eq!(evs[3].types, ["x"]);
        assert_eq!(evs[4].inputs, ["z"]);
        let iv = &evs[5];
        assert_eq!(iv.types, ["ready"]);
        assert_eq!(iv.filters["names"], ["ubuntu"]);
        assert_eq!(iv.filters["versions"], ["1.*"]);
        assert_eq!(event_names(w.on.iter().flatten()).len(), 5);
    }

    #[test]
    fn uses_and_refs() {
        let u = uses_facts("actions/checkout@v4");
        assert_eq!(
            (u.kind.as_str(), u.repository.as_str(), u.ref_kind.as_str()),
            ("action", "actions/checkout", "semver-tag")
        );
        assert_eq!(uses_facts("o/r@0123456").ref_kind, "short-sha");
        assert_eq!(uses_facts(&format!("o/r@{}", "a".repeat(40))).ref_kind, "full-sha");
        assert_eq!(uses_facts("o/r@${{ x }}").ref_kind, "other-tag-or-branch");
        assert!(uses_facts("o/r@${{ x }}").dynamic);
        let w = uses_facts("o/r/.github/workflows/w.yml@main");
        assert_eq!((w.kind.as_str(), w.ref_kind.as_str()), ("reusable-workflow", "other-tag-or-branch"));
        let l = uses_facts("$/x/y");
        assert_eq!((l.kind.as_str(), l.path.as_str()), ("local", "./x/y"));
        let d = uses_facts(&format!("docker://alpine:3@sha256:{}", "0".repeat(64)));
        assert_eq!((d.kind.as_str(), d.ref_kind.as_str()), ("docker", "digest"));
        let d = uses_facts("docker://alpine:3");
        assert_eq!((d.git_ref.as_str(), d.ref_kind.as_str()), ("", "none"));
        let i = uses_facts("foo");
        assert_eq!((i.kind.as_str(), i.ref_kind.as_str()), ("invalid", ""));
    }

    #[test]
    fn if_conditions() {
        let s = |v: &str| Str { value: v.to_string(), ..Default::default() };
        assert_eq!(if_fact(Some(&s(" ${{ a == 'b' }} "))).unwrap(), "a == 'b'");
        assert_eq!(if_fact(Some(&s("success()"))).unwrap(), "success()");
        assert_eq!(if_fact(None), None);
    }
}
