//! `walkStrings` (rule_batch_h_helpers.go): every string of a syntax tree.
//!
//! Go reads the tree with reflection, so that a field added to the syntax tree is never forgotten by the rules that
//! need to see every expression. The port lists the fields, in the order of the Go structs; a field added to the
//! syntax tree must be added here too. Like the reflection it visits only the exported fields: of a workflow, not
//! the callers of a reusable workflow, but the events of the workflows which run an action (`ActionFile.Callers`).
//! A scalar of a matrix is given as a string without quoting or source (Go's `&String{Value, Pos}`).

use jactionlint_workflow::ast::*;

/// A callback of the walk.
pub type StrFn<'f> = dyn FnMut(&Str) + 'f;

/// `walkStrings` of a workflow.
pub fn walk_workflow_strings(w: &Workflow, f: &mut StrFn<'_>) {
    opt(&w.name, f);
    opt(&w.description, f);
    opt(&w.run_name, f);
    for e in w.on.iter().flatten() {
        walk_event(e, f);
    }
    if let Some(p) = &w.permissions {
        walk_permissions(p, f);
    }
    opt(&w.cache_mode, f);
    walk_env(w.env.as_ref(), f);
    walk_defaults(w.defaults.as_ref(), f);
    walk_concurrency(w.concurrency.as_ref(), f);
    for j in w.jobs.iter().flat_map(|m| m.values()) {
        walk_job_strings(j, f);
    }
    if let Some(a) = &w.action {
        walk_action_file(a, f);
    }
}

/// `walkStrings` of a job.
pub fn walk_job_strings(j: &Job, f: &mut StrFn<'_>) {
    f(&j.id);
    opt(&j.name, f);
    for n in j.needs.iter().flatten() {
        f(n);
    }
    if let Some(r) = &j.runs_on {
        for l in r.labels.iter().flatten() {
            f(l);
        }
        opt(&r.labels_expr, f);
        opt(&r.group, f);
    }
    if let Some(p) = &j.permissions {
        walk_permissions(p, f);
    }
    opt(&j.cache_mode, f);
    if let Some(e) = &j.environment {
        opt(&e.name, f);
        opt(&e.expression, f);
        opt(&e.url, f);
        walk_bool(e.deployment.as_ref(), f);
    }
    walk_concurrency(j.concurrency.as_ref(), f);
    for o in j.outputs.iter().flat_map(|m| m.values()) {
        f(&o.name);
        f(&o.value);
    }
    walk_env(j.env.as_ref(), f);
    walk_defaults(j.defaults.as_ref(), f);
    opt(&j.if_, f);
    for s in j.steps.iter().flatten() {
        walk_step_strings(s, f);
    }
    walk_float(j.timeout_minutes.as_ref(), f);
    walk_float(j.cancel_timeout_minutes.as_ref(), f);
    if let Some(s) = &j.strategy {
        walk_strategy(s, f);
    }
    walk_bool(j.continue_on_error.as_ref(), f);
    if let Some(c) = &j.container {
        walk_container(c, f);
    }
    if let Some(s) = &j.services {
        for s in s.value.iter().flat_map(|m| m.values()) {
            f(&s.name);
            walk_container(&s.container, f);
        }
        opt(&s.expression, f);
    }
    if let Some(c) = &j.workflow_call {
        opt(&c.uses, f);
        for i in c.inputs.iter().flat_map(|m| m.values()) {
            f(&i.name);
            f(&i.value);
        }
        for s in c.secrets.iter().flat_map(|m| m.values()) {
            f(&s.name);
            f(&s.value);
        }
    }
    if let Some(s) = &j.snapshot {
        opt(&s.image_name, f);
        opt(&s.version, f);
        opt(&s.if_, f);
    }
}

/// `walkStrings` of a step, with the steps of a `parallel:` group.
pub fn walk_step_strings(s: &Step, f: &mut StrFn<'_>) {
    opt(&s.id, f);
    opt(&s.if_, f);
    opt(&s.name, f);
    match &s.exec {
        Some(Exec::Action(a)) => {
            opt(&a.uses, f);
            for i in a.inputs.iter().flat_map(|m| m.values()) {
                f(&i.name);
                f(&i.value);
            }
            opt(&a.inputs_expression, f);
            for i in &a.input_inserts {
                f(i);
            }
            opt(&a.entrypoint, f);
            opt(&a.args, f);
        }
        Some(Exec::Run(r)) => {
            opt(&r.run, f);
            opt(&r.shell, f);
            opt(&r.working_directory, f);
        }
        Some(Exec::Wait(w)) => {
            for n in w.names.iter().flatten() {
                f(n);
            }
        }
        Some(Exec::Cancel(c)) => opt(&c.name, f),
        Some(Exec::Parallel(p)) => {
            for s in p.steps.iter().flatten() {
                walk_step_strings(s, f);
            }
        }
        None => {}
    }
    walk_env(s.env.as_ref(), f);
    walk_bool(s.continue_on_error.as_ref(), f);
    walk_float(s.timeout_minutes.as_ref(), f);
    walk_bool(s.background.as_ref(), f);
}

fn opt(s: &Option<Str>, f: &mut StrFn<'_>) {
    if let Some(s) = s {
        f(s);
    }
}

fn walk_bool(b: Option<&Bool>, f: &mut StrFn<'_>) {
    if let Some(b) = b {
        opt(&b.expression, f);
    }
}

fn walk_int(b: Option<&Int>, f: &mut StrFn<'_>) {
    if let Some(b) = b {
        opt(&b.expression, f);
    }
}

fn walk_float(b: Option<&Float>, f: &mut StrFn<'_>) {
    if let Some(b) = b {
        opt(&b.expression, f);
    }
}

fn walk_filter(x: &Option<WebhookEventFilter>, f: &mut StrFn<'_>) {
    if let Some(x) = x {
        f(&x.name);
        for v in &x.values {
            f(v);
        }
    }
}

fn walk_list(l: &Option<Vec<Str>>, f: &mut StrFn<'_>) {
    for s in l.iter().flatten() {
        f(s);
    }
}

fn walk_event(e: &Event, f: &mut StrFn<'_>) {
    match e {
        Event::Webhook(w) => {
            f(&w.hook);
            walk_list(&w.types, f);
            walk_filter(&w.branches, f);
            walk_filter(&w.branches_ignore, f);
            walk_filter(&w.tags, f);
            walk_filter(&w.tags_ignore, f);
            walk_filter(&w.paths, f);
            walk_filter(&w.paths_ignore, f);
            walk_list(&w.workflows, f);
        }
        Event::Schedule(s) => {
            for e in &s.schedules {
                opt(&e.cron, f);
                opt(&e.timezone, f);
            }
        }
        Event::WorkflowDispatch(d) => {
            for i in d.inputs.iter().flat_map(|m| m.values()) {
                f(&i.name);
                opt(&i.description, f);
                walk_bool(i.required.as_ref(), f);
                opt(&i.default, f);
                walk_list(&i.options, f);
            }
        }
        Event::RepositoryDispatch(r) => walk_list(&r.types, f),
        Event::WorkflowCall(c) => {
            for i in c.inputs.iter().flatten() {
                f(&i.name);
                opt(&i.description, f);
                opt(&i.default, f);
                walk_bool(i.required.as_ref(), f);
            }
            for s in c.secrets.iter().flat_map(|m| m.values()) {
                f(&s.name);
                opt(&s.description, f);
                walk_bool(s.required.as_ref(), f);
            }
            for o in c.outputs.iter().flat_map(|m| m.values()) {
                f(&o.name);
                opt(&o.description, f);
                opt(&o.value, f);
            }
        }
        Event::ImageVersion(i) => {
            walk_list(&i.types, f);
            walk_list(&i.names, f);
            walk_list(&i.versions, f);
        }
    }
}

fn walk_permissions(p: &Permissions, f: &mut StrFn<'_>) {
    opt(&p.all, f);
    for s in p.scopes.iter().flat_map(|m| m.values()) {
        f(&s.name);
        f(&s.value);
    }
}

pub fn walk_env(e: Option<&Env>, f: &mut StrFn<'_>) {
    let Some(e) = e else { return };
    for v in e.vars.iter().flat_map(|m| m.values()) {
        f(&v.name);
        f(&v.value);
    }
    opt(&e.expression, f);
    for i in &e.inserts {
        f(i);
    }
}

fn walk_defaults(d: Option<&Defaults>, f: &mut StrFn<'_>) {
    if let Some(r) = d.and_then(|d| d.run.as_ref()) {
        opt(&r.shell, f);
        opt(&r.working_directory, f);
        opt(&r.expression, f);
    }
}

pub fn walk_concurrency(c: Option<&Concurrency>, f: &mut StrFn<'_>) {
    let Some(c) = c else { return };
    opt(&c.group, f);
    walk_bool(c.cancel_in_progress.as_ref(), f);
    opt(&c.queue, f);
    opt(&c.expression, f);
}

pub fn walk_strategy(s: &Strategy, f: &mut StrFn<'_>) {
    if let Some(m) = &s.matrix {
        for r in m.rows.iter().flat_map(|m| m.values()) {
            opt(&r.name, f);
            for v in &r.values {
                walk_raw(v, f);
            }
            opt(&r.expression, f);
        }
        for c in [&m.include, &m.exclude].into_iter().flatten() {
            for c in &c.combinations {
                for a in c.assigns.iter().flat_map(|m| m.values()) {
                    f(&a.key);
                    walk_raw(&a.value, f);
                }
                opt(&c.expression, f);
            }
            opt(&c.expression, f);
        }
        opt(&m.expression, f);
    }
    opt(&s.expression, f);
    walk_bool(s.fail_fast.as_ref(), f);
    walk_int(s.max_parallel.as_ref(), f);
}

/// A scalar of a matrix is given as `&String{Value: s.Value, Pos: s.Pos()}`.
fn walk_raw(v: &RawYamlValue, f: &mut StrFn<'_>) {
    match v {
        RawYamlValue::Object { props, .. } => {
            for v in props.values() {
                walk_raw(v, f);
            }
        }
        RawYamlValue::Array { elems, .. } => {
            for v in elems {
                walk_raw(v, f);
            }
        }
        RawYamlValue::String { value, pos, .. } => f(&Str { value: value.clone(), pos: *pos, ..Default::default() }),
    }
}

pub fn walk_container(c: &Container, f: &mut StrFn<'_>) {
    opt(&c.image, f);
    opt(&c.expression, f);
    if let Some(cr) = &c.credentials {
        opt(&cr.username, f);
        opt(&cr.password, f);
        opt(&cr.expression, f);
    }
    walk_env(c.env.as_ref(), f);
    walk_list(&c.ports, f);
    opt(&c.ports_expression, f);
    walk_list(&c.volumes, f);
    opt(&c.volumes_expression, f);
    opt(&c.options, f);
    opt(&c.command, f);
    opt(&c.entrypoint, f);
}

fn walk_action_file(a: &ActionFile, f: &mut StrFn<'_>) {
    opt(&a.name, f);
    opt(&a.author, f);
    opt(&a.description, f);
    for i in &a.inputs {
        f(&i.id);
        opt(&i.description, f);
        walk_bool(i.required.as_ref(), f);
        opt(&i.default, f);
        opt(&i.deprecation_message, f);
    }
    for o in &a.outputs {
        f(&o.id);
        opt(&o.description, f);
        opt(&o.value, f);
    }
    if let Some(r) = &a.runs {
        opt(&r.using, f);
        for s in r.steps.iter().flatten() {
            walk_step_strings(s, f);
        }
        opt(&r.main, f);
        opt(&r.image, f);
        opt(&r.pre_if, f);
        opt(&r.post_if, f);
    }
    for c in a.callers.iter().flat_map(|c| c.callers.iter()) {
        for e in &c.events {
            walk_event(e, f);
        }
    }
}
