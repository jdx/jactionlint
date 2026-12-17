//! The port of rule_anonymous_definition.go: workflows and jobs without a `name:`. GitHub shows such a workflow with
//! its file path in the UI, which makes it hard to tell which definition runs.
//! <https://docs.github.com/en/actions/writing-workflows/workflow-syntax-for-github-actions#name>

use jactionlint_config::Config;
use jactionlint_core::gofmt::go_quote;
use jactionlint_core::{Fix, NoFix, NoFixCode, TextEdit};
use jactionlint_fix::render_yaml_value;
use jactionlint_workflow::ast::{Job, Pos, Workflow};

use crate::pass::{Pass, VisitResult};
use crate::rule::{ActionScope, Rule, RuleBase, RuleFactory};
use crate::support::helpers::{first_key_line, is_copilot_setup_steps, next_line_start};
use crate::support::sites::{src_line_break, src_line_end, src_line_start};

const ID: &str = "anonymous-definition";

/// `RuleAnonymousDefinition`. The path and the source of the file decide the fix.
pub struct RuleAnonymousDefinition {
    base: RuleBase,
    path: String,
    src: Vec<u8>,
}

fn no_fix(code: NoFixCode, reason: &str) -> NoFix {
    NoFix { code, reason: reason.to_string(), option: String::new() }
}

/// `anonymousNoFixShape`.
fn no_fix_shape() -> NoFix {
    no_fix(
        NoFixCode::UnsupportedShape,
        "the workflow is not written as a block mapping at the first column, add the top-level \"name:\" by hand",
    )
}

/// `filepath.Base` with `/` as the separator.
fn go_base(path: &str) -> &str {
    if path.is_empty() {
        return ".";
    }
    let p = path.trim_end_matches('/');
    if p.is_empty() {
        return "/";
    }
    p.rsplit('/').next().unwrap_or(p)
}

/// `filepath.Ext`.
fn go_ext(path: &str) -> &str {
    match path.rfind(['.', '/']) {
        Some(i) if path.as_bytes()[i] == b'.' => &path[i..],
        _ => "",
    }
}

impl RuleAnonymousDefinition {
    pub fn new(path: &str, src: &[u8]) -> RuleAnonymousDefinition {
        RuleAnonymousDefinition {
            base: RuleBase::new(ID, "Checks that workflows and jobs have a \"name:\""),
            path: path.to_string(),
            src: src.to_vec(),
        }
    }

    /// `jobNameEdit`: the edit which puts "name: {id}" as the first key of the job. The job must be a block mapping
    /// which starts on the line after its key. GitHub shows the ID of a job without a name, so the fix does not change
    /// how the job is displayed.
    fn job_name_edit(&self, n: &Job) -> Option<TextEdit> {
        let src = self.src.as_slice();
        let start = src_line_start(src, n.id.pos.line)?;
        if src.is_empty() || start > src.len() {
            return None;
        }
        let end = src_line_end(src, start);
        let line = &src[start..end];
        let indent = line.iter().take_while(|&&b| b == b' ').count();
        let trimmed = &line[indent..];
        if indent == 0 || n.id.pos.col != indent + 1 {
            return None;
        }
        // "id:" with an optional comment and nothing else
        let trim_right = |s: &[u8]| -> Vec<u8> {
            let k = s.iter().rposition(|&b| b != b' ' && b != b'\t').map_or(0, |p| p + 1);
            s[..k].to_vec()
        };
        let mut key = trim_right(trimmed);
        if let Some(c) = key.windows(2).position(|w| w == b" #") {
            key = trim_right(&key[..c]);
        }
        let id = &n.id.value;
        let key = String::from_utf8_lossy(&key);
        if key != format!("{id}:") && key != format!("{}:", go_quote(id)) && key != format!("'{id}':") {
            return None;
        }
        // The indentation of the first child
        let mut off = next_line_start(src, end);
        while let Some(o) = off {
            let e = src_line_end(src, o);
            let l = &src[o..e];
            let child_indent = l.iter().take_while(|&&b| b == b' ').count();
            let t = &l[child_indent..];
            if t.is_empty() || t.starts_with(b"#") {
                off = next_line_start(src, e);
                continue;
            }
            if child_indent <= indent {
                return None;
            }
            let at = next_line_start(src, end)?;
            let new_text =
                format!("{}name: {}{}", " ".repeat(child_indent), render_yaml_value(&n.id.value), src_line_break(src));
            return Some(TextEdit { start: at, end: at, new_text });
        }
        None
    }

    /// `deriveName`: a name for the workflow from its file name, or else the ID of its only job.
    fn derive_name(&self, n: &Workflow) -> String {
        // filepath.Base(filepath.ToSlash(path)): on Windows `\` separates too
        let path = jactionlint_config::gopath::to_slash(&self.path);
        let base = go_base(&path);
        if !self.path.is_empty() && !base.starts_with('<') {
            let stem = &base[..base.len() - go_ext(base).len()];
            if !stem.is_empty() && stem != "." {
                return stem.to_string();
            }
        }
        match &n.jobs {
            Some(jobs) if jobs.len() == 1 => jobs.values().next().map(|j| j.id.value.clone()).unwrap_or_default(),
            _ => String::new(),
        }
    }
}

impl Pass for RuleAnonymousDefinition {
    fn visit_workflow_pre(&mut self, n: &Workflow) -> VisitResult {
        if n.name.is_some() || is_copilot_setup_steps(&self.path) {
            return Ok(());
        }
        const MSG: &str = "workflow has no \"name:\", so GitHub shows its file path in the Actions UI. add a top-level \"name:\" to make the workflow recognizable";
        let Some(line) = first_key_line(&self.src) else {
            self.base.report_id(ID, Pos::new(1, 1), MSG);
            self.base.no_fix_last(no_fix_shape());
            return Ok(());
        };
        let pos = Pos::new(line, 1);
        let name = self.derive_name(n);
        if name.is_empty() {
            self.base.report_id(ID, pos, MSG);
            self.base.no_fix_last(no_fix(
                NoFixCode::NeedsJudgment,
                "the file name is not known and the workflow has no single job to name it after, choose a name by hand",
            ));
            return Ok(());
        }
        let Some(at) = src_line_start(&self.src, line) else {
            self.base.report_id(ID, pos, MSG);
            return Ok(());
        };
        let text = format!("name: {}{}", render_yaml_value(&name), src_line_break(&self.src));
        self.base.report_with_fix(
            ID,
            pos,
            MSG,
            Some(Fix {
                description: format!("Add name: {name}"),
                unsafe_: false,
                edits: vec![TextEdit { start: at, end: at, new_text: text }],
            }),
        );
        Ok(())
    }

    fn visit_job_pre(&mut self, n: &Job) -> VisitResult {
        if n.name.is_some() || n.workflow_call.is_some() || is_copilot_setup_steps(&self.path) {
            // A job which calls a reusable workflow is shown as "caller / called job" and is not reported
            return Ok(());
        }
        let msg = format!(
            "job {} has no \"name:\", so the Actions UI shows only its ID. add a \"name:\" to describe what the job does",
            go_quote(&n.id.value)
        );
        if let Some(edit) = self.job_name_edit(n) {
            let fix = Fix {
                description: format!("Add name: {} to job {}", n.id.value, n.id.value),
                unsafe_: false,
                edits: vec![edit],
            };
            self.base.report_with_fix(ID, n.id.pos, msg, Some(fix));
            return Ok(());
        }
        self.base.report_id(ID, n.id.pos, msg);
        self.base.no_fix_last(no_fix(
            NoFixCode::UnsupportedShape,
            "the job is not written as a block mapping that starts on the next line, add the \"name:\" by hand",
        ));
        Ok(())
    }
}

impl Rule for RuleAnonymousDefinition {
    fn base(&self) -> &RuleBase {
        &self.base
    }
    fn base_mut(&mut self) -> &mut RuleBase {
        &mut self.base
    }
}

/// The factory of the rule, which `rule::PORTED` lists.
pub static FACTORY: RuleFactory = RuleFactory {
    name: ID,
    ids: &[ID],
    action: ActionScope::NotApplicable,
    action_except: &[],
    new: |env| {
        let on = match env.config.as_deref() {
            Some(c) => c.rule_enabled(ID),
            None => Config::default().rule_enabled(ID),
        };
        if !on {
            return Vec::new();
        }
        vec![Box::new(RuleAnonymousDefinition::new(env.path, env.src))]
    },
};

#[cfg(test)]
mod tests {
    use super::*;
    use crate::pass::Visitor;

    const JOB: &str = "    runs-on: ubuntu-latest\n    steps:\n      - run: echo\n";

    /// The lines of the findings, and whether each has a reason for having no fix.
    type Found = Vec<(usize, Option<NoFixCode>)>;

    fn lint(path: &str, src: &str) -> Found {
        let (w, errs) = jactionlint_workflow::parse(src);
        assert!(errs.is_empty(), "{errs:?}");
        let mut r = RuleAnonymousDefinition::new(path, src.as_bytes());
        let mut v = Visitor::new();
        v.add_pass(&mut r);
        v.visit(&w.unwrap()).unwrap();
        r.base.take_errs().iter().map(|e| (e.line, e.no_fix.as_ref().map(|n| n.code))).collect()
    }

    #[test]
    fn anonymous_definition() {
        let cases: Vec<(&str, &str, String, Found)> = vec![
            (
                "workflow and job",
                ".github/workflows/ci-build.yaml",
                format!("on: push\njobs:\n  build:\n{JOB}"),
                vec![(1, None), (3, None)],
            ),
            ("named workflow and job", "ci.yaml", format!("name: CI\non: push\njobs:\n  build:\n    name: Build\n{JOB}"), vec![]),
            (
                "after a comment and a document start",
                "ci.yaml",
                format!("# comment\n---\n\non: push\njobs:\n  b:\n{JOB}"),
                vec![(4, None), (6, None)],
            ),
            ("stdin uses the ID of the only job", "<stdin>", format!("on: push\njobs:\n  only-job:\n    name: x\n{JOB}"), vec![(1, None)]),
            (
                "stdin with several jobs has no workflow fix",
                "<stdin>",
                format!("on: push\njobs:\n  a:\n    name: x\n{JOB}  b:\n    name: y\n{JOB}"),
                vec![(1, Some(NoFixCode::NeedsJudgment))],
            ),
            (
                "job with a comment after the key and a CRLF source",
                "ci.yaml",
                "name: x\r\non: push\r\njobs:\r\n  build: # the build\r\n    runs-on: ubuntu-latest\r\n    steps:\r\n      - run: echo\r\n".to_string(),
                vec![(4, None)],
            ),
            (
                "job in the flow style has no fix",
                "ci.yaml",
                "name: x\non: push\njobs:\n  build: {runs-on: ubuntu-latest, steps: [{run: echo}]}\n".to_string(),
                vec![(4, Some(NoFixCode::UnsupportedShape))],
            ),
            (
                "a job which calls a reusable workflow",
                "ci.yaml",
                "name: x\non: push\njobs:\n  call:\n    uses: octo/repo/.github/workflows/w.yaml@v1\n".to_string(),
                vec![],
            ),
            (
                "a workflow in the flow style",
                "ci.yaml",
                "{on: push, jobs: {a: {name: x, runs-on: ubuntu-latest, steps: [{run: echo}]}}}\n".to_string(),
                vec![(1, Some(NoFixCode::UnsupportedShape))],
            ),
            ("the Copilot setup steps", "copilot-setup-steps.yml", format!("on: push\njobs:\n  copilot-setup-steps:\n{JOB}"), vec![]),
        ];
        for (what, path, src, want) in cases {
            assert_eq!(lint(path, &src), want, "{what}");
        }
    }

    #[test]
    fn derived_name_of_a_windows_path() {
        let src = format!("on: push\njobs:\n  a:\n{JOB}  b:\n{JOB}");
        let w = jactionlint_workflow::parse(&src).0.unwrap();
        let name = |path: &str| RuleAnonymousDefinition::new(path, src.as_bytes()).derive_name(&w);
        assert_eq!(name(".github/workflows/ci-build.yaml"), "ci-build");
        // the path shown on Windows has `\`, a name character elsewhere
        let want = if cfg!(windows) { "ci-build" } else { r".github\workflows\ci-build" };
        assert_eq!(name(r".github\workflows\ci-build.yaml"), want);
    }

    #[test]
    fn go_paths() {
        assert_eq!(go_base("a/b/ci.yaml"), "ci.yaml");
        assert_eq!(go_base("a/b/"), "b");
        assert_eq!(go_ext("ci.build.yaml"), ".yaml");
        assert_eq!(go_ext("a.d/ci"), "");
    }
}
