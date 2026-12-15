//! `jactionlint run --list` (list.go): the jobs and matrix cells that would run, as text or JSON.

use std::fmt::Write as _;
use std::io::Write;

use jactionlint_workflow::ast::{Job, Workflow};

use crate::cli::Options;
use crate::dryrun::one_line;
use crate::explain::explain_ref;
use crate::plan::{Cell, Plan, PlannedJob};
use crate::shell::{host_name, host_os, target_os};
use crate::util::{equal_fold, lower, relpath, trim_space};
use crate::value::{go_json_indent, json_string};

/// `runsOnText`.
fn runs_on_text(j: &Job) -> String {
    let Some(ro) = &j.runs_on else { return String::new() };
    if let Some(e) = &ro.labels_expr {
        return e.value.clone();
    }
    let ls: Vec<&str> = ro.labels.iter().flatten().map(|l| l.value.as_str()).collect();
    let mut s = ls.join(", ");
    if let Some(g) = &ro.group {
        s = format!("group {} {s}", g.value);
    }
    trim_space(&s).to_string()
}

/// `listensTo`.
pub(crate) fn listens_to(w: &Workflow, event: &str) -> bool {
    w.on.iter().flatten().any(|e| equal_fold(e.event_name(), event))
}

/// `writeText`.
pub(crate) fn write_text(w: &mut dyn Write, p: &Plan, root: &str, o: &Options) {
    let mut out = String::new();
    let mut title = relpath(root, &p.path);
    if let Some(n) = &p.workflow.name {
        title.push_str(&format!("  ({})", n.value));
    }
    let _ = writeln!(out, "{title}");
    if !listens_to(&p.workflow, &o.event) {
        let _ = writeln!(
            out,
            "  note: the workflow has no {} trigger, GitHub would not run it for that event",
            jactionlint_core::gofmt::go_quote(&o.event)
        );
    }
    let mut stage = 0;
    let mut dynamic = false;
    for pj in &p.jobs {
        if !pj.selected {
            continue;
        }
        if !pj.dynamic.is_empty() {
            dynamic = true;
        }
        if pj.stage != stage {
            stage = pj.stage;
            let _ = writeln!(out, "  stage {stage}");
        }
        write_job(&mut out, pj, o);
    }
    if dynamic {
        let _ = writeln!(
            out,
            "  note: a matrix that depends on another job's output is expanded when its turn comes{}",
            explain_ref("dynamic-matrix")
        );
    }
    let _ = w.write_all(out.as_bytes());
}

fn write_job(out: &mut String, pj: &PlannedJob, o: &Options) {
    let j = &pj.job;
    let mut notes: Vec<String> = Vec::new();
    if !pj.needs.is_empty() {
        notes.push(format!("needs: {}", pj.needs.join(", ")));
    }
    if let Some(wc) = &j.workflow_call {
        notes.push(format!("calls: {}", wc.uses.as_ref().map_or("", |u| u.value.as_str())));
    } else {
        let ro = runs_on_text(j);
        if !ro.is_empty() {
            notes.push(format!("runs-on: {ro}"));
        }
    }
    if let Some(c) = &j.if_ {
        notes.push(format!("if: {}", one_line(&c.value)));
    }
    let suffix = if notes.is_empty() { String::new() } else { format!("   {}", notes.join("   ")) };
    if !pj.dynamic.is_empty() {
        let _ = writeln!(out, "    {} (matrix known at run time: {}){suffix}", pj.id, trim_space(&pj.dynamic));
        return;
    }
    if pj.cells.is_empty() {
        let _ = writeln!(out, "    {} (matrix is empty, nothing runs){suffix}", pj.id);
        return;
    }
    for c in &pj.cells {
        let name = &c.name;
        let mut extra = String::new();
        if !c.display.is_empty() && &c.display != name {
            extra = format!("   name: {}", c.display);
        }
        if let Some(b) = c.if_ {
            extra.push_str(&format!("   => if is {b}"));
        }
        let mut line = suffix.clone();
        if !c.runs_on.is_empty() && j.workflow_call.is_none() {
            line = line.replacen(&format!("runs-on: {}", runs_on_text(j)), &format!("runs-on: {}", c.runs_on), 1);
        }
        let where_ = placement(o, pj, c);
        if !where_.is_empty() {
            extra = format!("   => {where_}{extra}");
        }
        let _ = writeln!(out, "    {name}{}{line}{extra}", c.detail());
    }
}

/// `writeJSON`: the plans as encoding/json writes them with an indent of two spaces.
pub(crate) fn write_json(w: &mut dyn Write, plans: &[Plan], root: &str, o: &Options) -> Result<(), String> {
    let mut s = String::new();
    if plans.is_empty() {
        s.push_str("[]");
    } else {
        s.push('[');
        for (pi, p) in plans.iter().enumerate() {
            if pi > 0 {
                s.push(',');
            }
            s.push_str("\n  {\n    \"workflow\": ");
            json_string(&mut s, &relpath(root, &p.path));
            if let Some(n) = p.workflow.name.as_ref().filter(|n| !n.value.is_empty()) {
                s.push_str(",\n    \"name\": ");
                json_string(&mut s, &n.value);
            }
            s.push_str(",\n    \"event\": ");
            json_string(&mut s, &o.event);
            s.push_str(",\n    \"jobs\": ");
            if p.jobs.is_empty() {
                s.push_str("[]");
            } else {
                s.push('[');
                for (ji, pj) in p.jobs.iter().enumerate() {
                    if ji > 0 {
                        s.push(',');
                    }
                    write_json_job(&mut s, pj)?;
                }
                s.push_str("\n    ]");
            }
            s.push_str("\n  }");
        }
        s.push_str("\n]");
    }
    s.push('\n');
    w.write_all(s.as_bytes()).map_err(|e| e.to_string())
}

fn write_json_job(s: &mut String, pj: &PlannedJob) -> Result<(), String> {
    let j = &pj.job;
    let field = |s: &mut String, name: &str, v: &str| {
        let _ = write!(s, ",\n        \"{name}\": ");
        json_string(s, v);
    };
    s.push_str("\n      {\n        \"id\": ");
    json_string(s, &pj.id);
    let _ = write!(s, ",\n        \"stage\": {}", pj.stage);
    let _ = write!(s, ",\n        \"selected\": {}", pj.selected);
    if !pj.needs.is_empty() {
        s.push_str(",\n        \"needs\": [");
        for (i, n) in pj.needs.iter().enumerate() {
            if i > 0 {
                s.push(',');
            }
            s.push_str("\n          ");
            json_string(s, n);
        }
        s.push_str("\n        ]");
    }
    let ro = runs_on_text(j);
    if !ro.is_empty() {
        field(s, "runs_on", &ro);
    }
    if let Some(u) = j.workflow_call.as_ref().and_then(|wc| wc.uses.as_ref()).filter(|u| !u.value.is_empty()) {
        field(s, "uses", &u.value);
    }
    if let Some(c) = &j.if_ {
        let t = one_line(&c.value);
        if !t.is_empty() {
            field(s, "if", &t);
        }
    }
    if !pj.dynamic.is_empty() {
        field(s, "dynamic_matrix", &pj.dynamic);
    }
    s.push_str(",\n        \"cells\": ");
    if pj.cells.is_empty() {
        s.push_str("[]");
    } else {
        s.push('[');
        for (i, c) in pj.cells.iter().enumerate() {
            if i > 0 {
                s.push(',');
            }
            s.push_str("\n          {\n            \"name\": ");
            json_string(s, &c.name);
            if let Some(m) = c.matrix.as_ref().filter(|m| !m.is_empty()) {
                s.push_str(",\n            \"matrix\": ");
                s.push_str(&go_json_indent(&jactionlint_expr::eval::Value::object(m.clone()), 6)?);
            }
            s.push_str("\n          }");
        }
        s.push_str("\n        ]");
    }
    s.push_str("\n      }");
    Ok(())
}

/// `placement`: where a cell would run with the options given: on this machine, in a container, or nowhere.
fn placement(o: &Options, pj: &PlannedJob, c: &Cell) -> String {
    let j = &pj.job;
    if j.workflow_call.is_some() {
        return String::new();
    }
    let labels: Vec<String> = if c.runs_on.is_empty() {
        Vec::new()
    } else {
        c.runs_on.split(',').map(|l| trim_space(l).to_string()).collect()
    };
    let has_services =
        j.services.as_ref().is_some_and(|s| s.value.as_ref().is_some_and(|v| !v.is_empty()) || s.expression.is_some());
    let target = target_os(&labels);
    if let Some(ct) = &j.container {
        let img = match &ct.image {
            Some(i) if !i.value.contains("${{") => format!(" {}", i.value),
            _ => String::new(),
        };
        return format!("runs in the job container{img}");
    }
    if !o.ro.container.is_empty() && !o.ro.no_containers && target == "linux" {
        return match crate::containers::image_for_labels(&labels, container_override(o), &o.image_map()) {
            Err(err) => format!("skipped: {err}"),
            Ok(img) => format!("runs in a container: {img}"),
        };
    }
    if !target.is_empty() && target != host_os() {
        let mut why = format!("skipped: needs {}", host_name(target));
        if target == "linux" {
            why.push_str(" (--container runs it in a Linux container)");
        }
        return why;
    }
    if has_services {
        return "runs on this machine with its services in containers".to_string();
    }
    String::new() // on this machine, which is not worth a note on every line
}

/// `containerOverride`.
fn container_override(o: &Options) -> &str {
    if o.ro.container == "default" { "" } else { &o.ro.container }
}

impl Options {
    /// `imageMap`.
    pub(crate) fn image_map(&self) -> std::collections::BTreeMap<String, String> {
        let mut m = std::collections::BTreeMap::new();
        for kv in &self.ro.images {
            if let Some((k, v)) = kv.split_once('=') {
                m.insert(lower(k), v.to_string());
            }
        }
        m
    }
}
