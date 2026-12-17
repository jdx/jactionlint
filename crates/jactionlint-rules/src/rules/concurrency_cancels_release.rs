//! The port of rule_concurrency_cancels_release.go: `cancel-in-progress` that cancels a release or a deployment
//! which is still running. A new push must not kill an in-flight release.

use jactionlint_core::gofmt::{go_equal_fold, go_quote, go_to_lower};
use jactionlint_core::{Fix, NoFix, NoFixCode, TextEdit};
use jactionlint_expr::{ExprNode, LogicalOpKind};
use jactionlint_shell::runscript::Command;
use jactionlint_workflow::ast::{
    Concurrency, Event, Exec, Job, Pos, Str, WebhookEvent, Workflow, go_space, is_expr_assigned,
};
use jactionlint_workflow::uses::UsesKind;

use super::release_commands::{TagState, release_command};
use super::triggers_util::{filter_is_empty, rule_enabled, tag_filter_matches};
use crate::pass::{Pass, VisitResult};
use crate::rule::{ActionScope, Rule, RuleBase, RuleFactory};
use crate::support::exprs::template_exprs;
use crate::support::posture::{action_input, flatten_steps, is_false_literal, is_true_literal, step_action};
use crate::support::refs::{
    CondTruth, Scenario, chain_of, condition_exprs, is_pull_request_event, job_ids_in_order, parse_template_exprs,
    ref_covers,
};
use crate::support::run_context::analyze_run;
use crate::support::source::SourceIndex;

const ID: &str = "concurrency-cancels-release";

/// `releaseScenario`: a way the workflow can be triggered other than by a pull request.
pub(crate) struct ReleaseScenario {
    pub(crate) sc: Scenario,
    /// The trigger is a release by itself: a tag push or a release event. Other triggers only matter when a job does
    /// something that looks like a release.
    high: bool,
    /// A second run for the same ref is a person starting it again: a tag push, a release or a manual run. With the
    /// ref in the group the second run only replaces the first one then, which is what the person wants.
    explicit: bool,
    /// The trigger for the message.
    what: String,
}

/// `RuleConcurrencyCancelsRelease`.
pub struct RuleConcurrencyCancelsRelease {
    base: RuleBase,
    src: Option<SourceIndex>,
    scenarios: Vec<ReleaseScenario>,
}

impl RuleConcurrencyCancelsRelease {
    pub fn new(src: &[u8]) -> RuleConcurrencyCancelsRelease {
        RuleConcurrencyCancelsRelease {
            base: RuleBase::new(
                ID,
                "Checks that cancel-in-progress does not cancel a release or a deployment which is running",
            ),
            src: (!src.is_empty()).then(|| SourceIndex::new(src)),
            scenarios: Vec::new(),
        }
    }
}

/// `deployTools`: the commands that deploy when they are given one of the verbs.
const DEPLOY_TOOLS: &[(&str, &[&str])] = &[
    ("wrangler", &["deploy", "publish"]),
    ("flyctl", &["deploy"]),
    ("fly", &["deploy"]),
    ("vercel", &["deploy"]),
    ("netlify", &["deploy"]),
    ("firebase", &["deploy"]),
    ("serverless", &["deploy"]),
    ("sls", &["deploy"]),
    ("cdk", &["deploy"]),
    ("docker", &["push"]),
    ("kubectl", &["apply", "rollout"]),
    ("helm", &["upgrade", "install"]),
    ("terraform", &["apply"]),
    ("goreleaser", &["release"]),
];

/// `launchers`: start a tool from a package: `bunx wrangler deploy`, `pnpm dlx wrangler deploy`, `aubx wrangler
/// deploy`.
pub(crate) const LAUNCHERS: &[&str] =
    &["npx", "bunx", "pnpx", "yarn", "pnpm", "bun", "npm", "aube", "aubx", "dlx", "exec", "x", "-y", "--yes"];

/// `deployCommand`: the command deploys or publishes something, and its description.
fn deploy_command(c: &Command) -> Option<String> {
    let words: Vec<String> = c.words.iter().map(|w| go_to_lower(&w.value)).collect();
    let i = words.iter().position(|w| !LAUNCHERS.contains(&w.as_str()))?;
    let tool = words[i].split('@').next().unwrap_or_default();
    let (_, verbs) = DEPLOY_TOOLS.iter().find(|(t, _)| *t == tool)?;
    let rest: Vec<&str> = words[i + 1..].iter().map(String::as_str).collect();
    if tool == "goreleaser" && goreleaser_releases_nothing(&rest) {
        return None;
    }
    rest.iter().find(|w| verbs.contains(w)).map(|w| format!("{tool} {w}"))
}

/// `goreleaserReleasesNothing`: the arguments of goreleaser make a run that publishes nothing: a snapshot, or a run
/// that skips the publish step (--skip-publish, --skip=publish, --skip publish, with other steps in the list as
/// well). Other skips (--skip=validate, --skip-validate, --skip=sign) still release.
fn goreleaser_releases_nothing(args: &[&str]) -> bool {
    let skips_publish = |list: &str| list.split(',').any(|s| s == "publish");
    for (i, w) in args.iter().enumerate() {
        if matches!(*w, "--snapshot" | "--snapshot=true" | "--skip-publish" | "--skip-publish=true") {
            return true;
        }
        if let Some(list) = w.strip_prefix("--skip=") {
            if skips_publish(list) {
                return true;
            }
        } else if *w == "--skip" && i + 1 < args.len() && skips_publish(args[i + 1]) {
            return true;
        }
    }
    false
}

/// `releaseActions`: actions that publish a release or deploy something.
const RELEASE_ACTIONS: &[&str] = &[
    "softprops/action-gh-release",
    "ncipollo/release-action",
    "actions/create-release",
    "actions/upload-release-asset",
    "marvinpinto/action-automatic-releases",
    "googleapis/release-please-action",
    "google-github-actions/release-please-action",
    "release-drafter/release-drafter",
    "pypa/gh-action-pypi-publish",
    "js-devtools/npm-publish",
    "rubygems/release-gem",
    "actions/deploy-pages",
    "peaceiris/actions-gh-pages",
    "cloudflare/wrangler-action",
    "cloudflare/pages-action",
    "azure/webapps-deploy",
    "aws-actions/amazon-ecs-deploy-task-definition",
    "google-github-actions/deploy-cloudrun",
    "google-github-actions/deploy-appengine",
    "amondnet/vercel-action",
    "nwtgck/actions-netlify",
    "jamesives/github-pages-deploy-action",
    "crazy-max/ghaction-github-release",
    "changesets/action",
    "semantic-release/semantic-release",
    "cycjimmy/semantic-release-action",
    "release-plz/action",
    "rymndhng/release-on-push-action",
    "mathieudutour/github-tag-action",
    "anothrnick/github-tag-action",
    "actions/publish-immutable-action",
    "taiki-e/create-gh-release-action",
];

/// `scenario.inputTruth`: the value of an input that is true or false in the scenario.
fn input_truth(sc: &Scenario, v: &str) -> CondTruth {
    let v = v.trim_matches(go_space);
    if is_true_literal(v) {
        return CondTruth::True;
    }
    if is_false_literal(v) {
        return CondTruth::False;
    }
    let (exprs, ok) = parse_template_exprs(v);
    if !ok || exprs.len() != 1 || !is_expr_assigned(v) {
        return CondTruth::Unknown;
    }
    sc.eval(&exprs[0])
}

/// The `outputs` of docker/build-push-action push the image in the scenario: an export is `type=registry`, or
/// `type=image` with `push=true`. `push: true` is only the shorthand for `type=registry`. The input takes one export
/// per line, each a CSV list of `key=value` options, which buildx reads with quotes. An entry without `=` is a path
/// to export to. An expression in `push=` is evaluated as the `push` input is; one that picks the type is not known,
/// so it does not count.
fn outputs_push(sc: &Scenario, outputs: &str) -> bool {
    outputs.lines().any(|line| {
        let (mut kind, mut push) = (String::new(), None);
        for field in csv_fields(line.trim_matches(go_space)) {
            let Some((k, v)) = field.split_once('=') else { continue };
            match go_to_lower(k.trim_matches(go_space)).as_str() {
                "type" => kind = go_to_lower(v.trim_matches(go_space)),
                "push" => push = Some(input_truth(sc, v)),
                _ => {}
            }
        }
        match kind.as_str() {
            "registry" => push != Some(CondTruth::False),
            "image" => push == Some(CondTruth::True),
            _ => false,
        }
    })
}

/// Splits a line of CSV on the commas outside double quotes and drops the quotes. A `${{ }}` expression is kept
/// whole, as GitHub replaces it before buildx reads the CSV: a comma or a quote in it, or a `}}` in one of its
/// string literals, is part of the expression.
fn csv_fields(line: &str) -> Vec<String> {
    let (mut out, mut cur, mut quoted) = (Vec::new(), String::new(), false);
    let mut rest = line;
    while let Some(c) = rest.chars().next() {
        if rest.starts_with("${{") {
            let len = expr_len(rest);
            cur.push_str(&rest[..len]);
            rest = &rest[len..];
            continue;
        }
        match c {
            '"' => quoted = !quoted,
            ',' if !quoted => out.push(std::mem::take(&mut cur)),
            _ => cur.push(c),
        }
        rest = &rest[c.len_utf8()..];
    }
    out.push(cur);
    out
}

/// The length of the `${{ }}` expression at the start of `s`, up to the first `}}` outside a string literal, or all
/// of `s` when it does not end. A quote in a literal is doubled (`'it''s'`), which leaves the literal and enters it
/// again.
fn expr_len(s: &str) -> usize {
    let mut in_str = false;
    let mut i = 3;
    let b = s.as_bytes();
    while i < b.len() {
        match b[i] {
            b'\'' => in_str = !in_str,
            b'}' if !in_str && b.get(i + 1) == Some(&b'}') => return i + 2,
            _ => {}
        }
        i += 1;
    }
    s.len()
}

/// `scenario.conditionIn`: evaluates the `if:` condition in the scenario. A missing condition is true.
pub(crate) fn condition_in(sc: &Scenario, c: Option<&Str>) -> CondTruth {
    let Some(c) = c else { return CondTruth::True };
    let (exprs, ok) = condition_exprs(Some(c));
    if !ok || exprs.len() != 1 || !is_expr_assigned(&c.value) && c.contains_expression() {
        return CondTruth::Unknown;
    }
    sc.eval(&exprs[0])
}

/// `releaseSignal`: why the job releases or deploys something when the workflow runs in the scenario, `None` if it
/// does not. A job or a step whose condition is false in the scenario is ignored.
pub(crate) fn release_signal(j: &Job, sc: &Scenario) -> Option<String> {
    if condition_in(sc, j.if_.as_ref()) == CondTruth::False {
        return None;
    }
    let id = go_quote(&j.id.value);
    // An environment is also used to scope secrets or variables for a test job ("ci", "${{ matrix.environment }}"),
    // so only one whose name (or, for an expression, a word in it) says it is a place to release to counts.
    if let Some(name) = j.environment.as_ref().and_then(|e| e.name.as_ref())
        && is_deployment_environment(&name.value)
    {
        return Some(format!("job {id} uses the environment {}", go_quote(&name.value)));
    }
    let windows = j
        .runs_on
        .as_ref()
        .and_then(|r| r.labels.as_ref())
        .is_some_and(|ls| ls.iter().any(|l| go_to_lower(&l.value).contains("windows")));
    let mut tags = TagState::default();
    for s in flatten_steps(j.steps.as_deref().unwrap_or_default()) {
        if condition_in(sc, s.if_.as_ref()) == CondTruth::False {
            continue;
        }
        match &s.exec {
            Some(Exec::Action(e)) => {
                let Some((_, u)) = step_action(s) else { continue };
                if u.kind != UsesKind::Action {
                    continue;
                }
                let canon = u.canonical_name();
                let name = go_to_lower(&canon);
                if RELEASE_ACTIONS.contains(&name.as_str()) {
                    return Some(format!("job {id} uses {}", go_quote(&canon)));
                }
                if name == "docker/build-push-action" {
                    if action_input(e, "push").is_some_and(|v| input_truth(sc, v) == CondTruth::True)
                        || action_input(e, "outputs").is_some_and(|v| outputs_push(sc, v))
                    {
                        return Some(format!("job {id} pushes a Docker image"));
                    }
                } else if name == "goreleaser/goreleaser-action" {
                    // A check or a snapshot build does not release anything
                    if let Some(v) = action_input(e, "args")
                        && v.split(go_space).any(|w| w == "release")
                        && !goreleaser_releases_nothing(
                            &go_to_lower(v).split(go_space).filter(|w| !w.is_empty()).collect::<Vec<_>>(),
                        )
                    {
                        return Some(format!("job {id} runs goreleaser release"));
                    }
                }
            }
            Some(Exec::Run(e)) => {
                if windows && e.shell.is_none() {
                    continue; // the default shell is not bash
                }
                let Some(run) = analyze_run(Some(e)) else { continue };
                for c in &run.script.commands {
                    if let Some(p) = c.publishes()
                        && !p.dry_run
                    {
                        return Some(format!("job {id} runs \"{} {}\"", p.tool, p.verb));
                    }
                    if let Some(what) = deploy_command(c) {
                        return Some(format!("job {id} runs \"{what}\""));
                    }
                    if let Some(what) = release_command(c) {
                        return Some(format!("job {id} runs \"{what}\""));
                    }
                    if let Some(what) = tags.observe(c) {
                        return Some(format!("job {id} runs a {what}"));
                    }
                    if tags.pushes_created_tag() {
                        return Some(format!("job {id} creates and pushes a tag"));
                    }
                }
            }
            _ => {}
        }
    }
    None
}

/// `deploymentEnvironmentWords`: the parts of an environment name that say it is something to release or deploy to.
const DEPLOYMENT_ENVIRONMENT_WORDS: &[&str] = &[
    "prod", "stag", "preview", "release", "deploy", "live", "publish", "pages", "pypi", "npm", "crates", "rubygems",
    "nuget", "maven",
];

fn is_deployment_environment(name: &str) -> bool {
    let name = go_to_lower(name);
    DEPLOYMENT_ENVIRONMENT_WORDS.iter().any(|w| name.contains(w))
}

fn is_literal_branch(p: &str) -> bool {
    !p.is_empty() && !p.contains(['*', '?', '[', ']', '+', '!', '\\'])
}

/// `callerEvent`: stands for the event of the caller of a reusable workflow in a scenario. github.event_name is the
/// caller's event, which is not known here, so the scenario has to leave it unknown for the expressions.
pub(crate) const CALLER_EVENT: &str = "";

/// `jobsInOrder`: the jobs in the order they are written.
pub(crate) fn jobs_in_order(n: &Workflow) -> Vec<&Job> {
    let Some(jobs) = &n.jobs else { return Vec::new() };
    job_ids_in_order(n).iter().filter_map(|id| jobs.get(id)).collect()
}

fn any_job_concurrency(n: &Workflow) -> bool {
    n.jobs.iter().flat_map(|m| m.values()).any(|j| j.concurrency.is_some())
}

fn scenario(event: &str, ref_prefix: &str) -> Scenario {
    Scenario { event: event.to_string(), ref_: String::new(), ref_prefix: ref_prefix.to_string() }
}

/// `pushScenarios`: the scenarios of a push event: one for pushed tags when the tag filter lets some through, one per
/// pattern of the branch filter (with the exact ref for the name of a branch), one for the branches of a
/// `branches-ignore` filter and one for the tags of a `tags-ignore` filter. A push without either filter runs for
/// branches and for tags, and a filter of one kind only leaves out the refs of the other kind; with filters of both
/// kinds each kind follows its own. concurrency-limits evaluates its release jobs in the same scenarios, so that both
/// rules know the same of the ref.
pub(crate) fn push_scenarios(we: &WebhookEvent) -> Vec<ReleaseScenario> {
    let rs = |sc, high, explicit, what: String| ReleaseScenario { sc, high, explicit, what };
    let mut out = Vec::new();
    let tags = !filter_is_empty(we.tags.as_ref());
    let tags_ignore = !filter_is_empty(we.tags_ignore.as_ref());
    let branches = !filter_is_empty(we.branches.as_ref());
    let branches_ignore = !filter_is_empty(we.branches_ignore.as_ref());
    let unfiltered = !tags && !tags_ignore && !branches && !branches_ignore;
    // A tags filter that lets no tag through (`tags: ['!**']`) leaves no tag
    if tag_filter_matches(we.tags.as_ref()) {
        out.push(rs(scenario("push", "refs/tags/"), true, true, "pushes of tags".to_string()));
    }
    if branches {
        for b in &we.branches.as_ref().expect("the filter is not empty").values {
            let mut sc = scenario("push", "refs/heads/");
            if is_literal_branch(&b.value) {
                sc.ref_ = format!("refs/heads/{}", b.value);
                sc.ref_prefix.clear();
            }
            out.push(rs(sc, false, false, format!("pushes to {}", go_quote(&b.value))));
        }
    }
    // A scenario per kind keeps the ref type known (`push: ${{ github.ref_type == 'tag' }}`). Neither is a release
    // by itself: only a job that releases makes the workflow one, so a test workflow that runs for any push is not
    // reported.
    if !branches && (branches_ignore || unfiltered) {
        out.push(rs(scenario("push", "refs/heads/"), false, false, "pushes".to_string()));
    }
    if !tags && (tags_ignore || unfiltered) {
        out.push(rs(scenario("push", "refs/tags/"), false, true, "pushes of tags".to_string()));
    }
    out
}

impl RuleConcurrencyCancelsRelease {
    fn push(&mut self, sc: Scenario, high: bool, explicit: bool, what: impl Into<String>) {
        self.scenarios.push(ReleaseScenario { sc, high, explicit, what: what.into() });
    }

    /// `check`: reports the concurrency block when it cancels a release. `jobs` are the jobs it covers.
    fn check(&mut self, c: &Concurrency, jobs: &[&Job], job_level: bool) {
        let Some(cancel) = &c.cancel_in_progress else { return };
        let group_refs = c.group.as_ref().map(group_value_refs).unwrap_or_default();
        let mut why = None;
        for sc in &self.scenarios {
            if !sc.sc.is_true(Some(cancel))
                || group_unique_per_run(c.group.as_ref(), &sc.sc)
                || (sc.explicit && group_separates_refs(&group_refs))
                || group_is_scoped_to_release(&group_refs, &sc.sc.event)
            {
                continue;
            }
            if let Some(signal) = jobs.iter().find_map(|j| release_signal(j, &sc.sc)) {
                why = Some(format!("{signal} and the workflow runs for {}", sc.what));
            } else if sc.high && !job_level {
                why = Some(format!("the workflow runs for {}", sc.what));
            } else {
                continue;
            }
            break;
        }
        if let Some(why) = why {
            self.report(c, &why);
        }
    }

    fn report(&mut self, c: &Concurrency, why: &str) {
        let cancel = c.cancel_in_progress.as_ref().expect("checked by the caller");
        let pos = if cancel.pos.line == 0 { c.pos } else { cancel.pos };
        let msg = format!(
            "\"cancel-in-progress\" is enabled here ({why}), so a new run cancels a release or deployment which is still running and can leave it half done. set \"cancel-in-progress: false\" (or remove it) to let the running one finish first. keep the group per ref or tag so that unrelated releases do not wait for each other, and add \"queue: max\" when no release may be skipped (otherwise a newer pending run replaces an older pending one)"
        );
        let (fix, no_fix) = if cancel.expression.is_some() || !cancel.value {
            // An expression decides at run time which runs cancel: setting a literal would change that
            (
                None,
                (
                    NoFixCode::NeedsJudgment,
                    "\"cancel-in-progress\" is an expression, so which runs it cancels is decided when the workflow runs. write the condition that keeps releases from being cancelled by hand",
                ),
            )
        } else if let Some(edit) = self.cancel_edit(cancel.pos) {
            let fix = Fix {
                description: "Set cancel-in-progress to false".to_string(),
                // A queued run now waits for the running one instead of replacing it
                unsafe_: true,
                edits: vec![edit],
            };
            self.base.report_with_fix(ID, pos, msg, Some(fix));
            return;
        } else {
            (
                None,
                (
                    NoFixCode::UnsupportedShape,
                    "\"cancel-in-progress\" is not a plain true that the fix can edit exactly, set it to false by hand",
                ),
            )
        };
        self.base.report_with_fix(ID, pos, msg, fix);
        self.base.no_fix_last(NoFix { code: no_fix.0, reason: no_fix.1.to_string(), option: String::new() });
    }

    /// `cancelEdit`: the edit that changes the literal `true` at the position to `false`.
    fn cancel_edit(&self, p: Pos) -> Option<TextEdit> {
        let idx = self.src.as_ref()?;
        if p.line == 0 {
            return None;
        }
        let off = idx.offset_of(p)?;
        let src = &idx.src;
        if off < src.len() && (src[off] == b'"' || src[off] == b'\'') {
            return None; // a quoted "true" is a string, not a boolean
        }
        if off + 4 > src.len() || !src[off..off + 4].eq_ignore_ascii_case(b"true") {
            return None;
        }
        if off + 4 < src.len() && !matches!(src[off + 4], b' ' | b'\t' | b'\r' | b'\n' | b'#' | b',' | b'}') {
            return None;
        }
        Some(TextEdit { start: off, end: off + 4, new_text: "false".to_string() })
    }
}

/// The context references whose value is in the group: those written in it, in an operand of `||` or `&&` that can be
/// its value, or in an argument of format(), join() or toJSON(). A reference that is only compared or tested
/// (`${{ startsWith(github.ref, 'refs/tags/') }}`, `${{ github.ref && 'publish' }}`) gives a value that many refs
/// share, so it is not one.
fn group_value_refs(g: &Str) -> Vec<Vec<String>> {
    fn collect(n: &ExprNode, out: &mut Vec<Vec<String>>) {
        match n {
            ExprNode::LogicalOp { kind, left, right } => match (kind, literal_truth(left)) {
                // `a && b` is b when a is truthy, and a only when a is falsy, which is an empty value that every ref
                // shares, so a is only a test. A falsy literal a is the value for every run.
                (LogicalOpKind::And, Some(false)) => {}
                (LogicalOpKind::And, _) => collect(right, out),
                // `a || b` is a when a is truthy and b when it is not. A truthy literal a is the value for every run.
                (LogicalOpKind::Or, Some(true)) => {}
                (LogicalOpKind::Or, _) => {
                    collect(left, out);
                    collect(right, out);
                }
            },
            ExprNode::FuncCall { callee, args, .. }
                if ["format", "join", "tojson"].iter().any(|f| go_equal_fold(callee, f)) =>
            {
                args.iter().for_each(|a| collect(a, out));
            }
            _ => {
                let (chain, _, ok) = chain_of(n);
                if ok {
                    out.push(chain);
                }
            }
        }
    }
    let mut out = Vec::new();
    for n in &template_exprs(g).0 {
        collect(n, &mut out);
    }
    out
}

/// Whether a literal is truthy, or None for a node that is not a literal.
fn literal_truth(n: &ExprNode) -> Option<bool> {
    match n {
        ExprNode::Null { .. } => Some(false),
        ExprNode::Bool { value, .. } => Some(*value),
        ExprNode::Int { value, .. } => Some(*value != 0),
        ExprNode::Float { value, .. } => Some(*value != 0.0 && !value.is_nan()),
        ExprNode::String { value, .. } => Some(!value.is_empty()),
        _ => None,
    }
}

/// `groupSeparatesRefs`: the group has something that differs between runs for different refs (the ref, the commit,
/// a run).
fn group_separates_refs(refs: &[Vec<String>]) -> bool {
    refs.iter().any(|r| [["github", "ref"], ["github", "ref_name"], ["github", "sha"]].iter().any(|d| ref_covers(r, d)))
}

/// `groupUniquePerRun`: the group has a different value for every run in the scenario, so no run can cancel another
/// one: it has github.run_id or github.run_number, possibly as the fallback of an empty value (`github.head_ref ||
/// github.run_id` is the run id for a push, where head_ref is empty).
fn group_unique_per_run(g: Option<&Str>, sc: &Scenario) -> bool {
    let Some(g) = g else { return false };
    let (exprs, ok) = template_exprs(g);
    ok && exprs.iter().any(|e| unique_per_run(sc, e))
}

/// `scenario.uniquePerRun`: the expression evaluates to something that differs between any two runs.
fn unique_per_run(sc: &Scenario, n: &ExprNode) -> bool {
    match n {
        ExprNode::LogicalOp { kind, left, right } => {
            if *kind != LogicalOpKind::Or {
                return false;
            }
            // `a || b` is a when a is truthy. A unique a is never empty, and an a that is empty here leaves b.
            if sc.eval(left) == CondTruth::False || pull_request_only(sc, left) {
                return unique_per_run(sc, right);
            }
            unique_per_run(sc, left)
        }
        ExprNode::FuncCall { callee, args, .. } => {
            (go_equal_fold(callee, "format") || go_equal_fold(callee, "join"))
                && args.iter().any(|a| unique_per_run(sc, a))
        }
        _ => {
            let (chain, _, ok) = chain_of(n);
            ok && chain.len() == 2 && chain[0] == "github" && (chain[1] == "run_id" || chain[1] == "run_number")
        }
    }
}

/// `scenario.pullRequestOnly`: the node reads a value that only the events of a pull request have, so that it is
/// empty when the scenario is another event: the number of the pull request and the pull request of the payload.
fn pull_request_only(sc: &Scenario, n: &ExprNode) -> bool {
    if sc.event.is_empty() || is_pull_request_event(&sc.event) {
        return false;
    }
    let (chain, _, ok) = chain_of(n);
    ok && chain.len() >= 3
        && chain[0] == "github"
        && chain[1] == "event"
        && (chain[2] == "number" || chain[2] == "pull_request")
}

/// `groupIsScopedToRelease`: the group names the release itself for a run of the event: the release of a release
/// event, or an input of a manual or reusable run. A second run then replaces a run for the same release only. The
/// inputs of a push of a tag are empty, so every tag shares the group.
fn group_is_scoped_to_release(refs: &[Vec<String>], event: &str) -> bool {
    refs.iter().any(|r| match event {
        "release" => ref_covers(r, &["github", "event", "release"]),
        "workflow_dispatch" | CALLER_EVENT => {
            ref_covers(r, &["github", "event", "inputs"]) || ref_covers(r, &["inputs"])
        }
        _ => false,
    })
}

impl Pass for RuleConcurrencyCancelsRelease {
    fn visit_workflow_pre(&mut self, n: &Workflow) -> VisitResult {
        self.scenarios.clear();
        if !rule_enabled(&self.base, ID) {
            return Ok(());
        }
        if n.concurrency.is_none() && !any_job_concurrency(n) {
            return Ok(());
        }
        for e in n.on.iter().flatten() {
            let name = e.event_name();
            match name {
                "pull_request" | "pull_request_target" | "pull_request_review" | "pull_request_review_comment" => {}
                "push" => {
                    if let Event::Webhook(we) = e {
                        self.scenarios.extend(push_scenarios(we));
                    }
                }
                "release" => self.push(scenario(name, "refs/tags/"), true, true, "release events"),
                "workflow_dispatch" => self.push(scenario(name, ""), false, true, "manual runs"),
                // github.event_name is the event of the caller, which is not known here
                "workflow_call" => self.push(scenario(CALLER_EVENT, ""), false, false, "calls from other workflows"),
                _ => self.push(scenario(name, ""), false, false, format!("{} events", go_quote(name))),
            }
        }
        if self.scenarios.is_empty() {
            return Ok(());
        }
        if let Some(c) = &n.concurrency {
            self.check(c, &jobs_in_order(n), false);
        }
        Ok(())
    }

    fn visit_job_pre(&mut self, n: &Job) -> VisitResult {
        if self.scenarios.is_empty() {
            return Ok(());
        }
        // The trigger of the workflow is not enough for a job: only a job that does the release is reported
        if let Some(c) = &n.concurrency {
            self.check(c, &[n], true);
        }
        Ok(())
    }
}

impl Rule for RuleConcurrencyCancelsRelease {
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
    new: |env| vec![Box::new(RuleConcurrencyCancelsRelease::new(env.src))],
};

#[cfg(test)]
mod tests;
