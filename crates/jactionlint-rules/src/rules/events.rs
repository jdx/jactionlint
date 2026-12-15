//! The port of rule_events.go: the events of `on:`, their filters, activity types and inputs, and the schedules.
//! <https://docs.github.com/en/actions/reference/workflows-and-actions/events-that-trigger-workflows>

pub mod cron;

use std::collections::HashSet;

use jactionlint_core::gofmt::{
    go_equal_fold, go_format_float, go_parse_float, go_quote, go_to_lower, quotes, sorted_quotes,
};
use jactionlint_data::timezones::load_location;
use jactionlint_data::webhooks::webhook;
use jactionlint_workflow::ast::{
    Event, ImageVersionEvent, Pos, Str, WebhookEvent, WebhookEventFilter, Workflow, WorkflowCallEvent,
    WorkflowCallEventInputType, WorkflowDispatchEvent, WorkflowDispatchEventInputType,
};

use crate::pass::{Pass, VisitResult};
use crate::rule::{ActionScope, Rule, RuleBase, RuleFactory};

/// `legacyEvents`: the events which the workflow schema of GitHub still lists but which the documentation of the
/// events that trigger workflows does not have any more, with what to say about each of them.
/// <https://github.com/actions/languageservices/blob/main/workflow-parser/src/workflow-v1.0.json>
fn legacy_event(hook: &str) -> Option<&'static str> {
    const CLASSIC: &str = "it belongs to classic Projects, which GitHub has sunset, and the documentation of the events that trigger workflows does not list it any more. remove it";
    match hook {
        "pull_request_comment" => Some(
            "it is not an event to run a workflow on. to run a workflow for a comment on a pull request, use \"issue_comment\"",
        ),
        "project" | "project_card" | "project_column" => Some(CLASSIC),
        _ => None,
    }
}

/// `RuleEvents`: checks the events of `on:`.
pub struct RuleEvents {
    base: RuleBase,
}

impl RuleEvents {
    pub fn new() -> RuleEvents {
        RuleEvents { base: RuleBase::new("events", "Checks for workflow trigger events at \"on:\"") }
    }

    fn check_event(&mut self, event: &Event) {
        match event {
            Event::Schedule(e) => {
                for s in &e.schedules {
                    if let Some(c) = &s.cron {
                        self.check_cron(c);
                    }
                    if let Some(tz) = &s.timezone {
                        self.check_timezone(tz);
                    }
                }
            }
            Event::WorkflowDispatch(e) => self.check_workflow_dispatch_event(e),
            Event::RepositoryDispatch(_) => {} // Nothing to do
            Event::WorkflowCall(e) => self.check_workflow_call_event(e),
            Event::Webhook(e) => self.check_webhook_event(e),
            Event::ImageVersion(e) => self.check_image_version_event(e),
        }
    }

    /// <https://docs.github.com/en/actions/learn-github-actions/workflow-syntax-for-github-actions#onschedule>
    fn check_cron(&mut self, spec: &Str) {
        let sched = match cron::parse(&spec.value) {
            Ok(s) => s,
            Err(e) => {
                self.base.report_id(
                    "invalid-cron",
                    spec.pos,
                    format!("invalid CRON format {} in schedule event: {e}", go_quote(&spec.value)),
                );
                return;
            }
        };

        let start = sched.next(&cron::Time::unix_local(0));
        let next = sched.next(&start);
        let diff = next.sub(&start) as f64;

        // (#14) https://docs.github.com/en/actions/reference/workflows-and-actions/events-that-trigger-workflows#scheduled-events
        //
        // > The shortest interval you can run scheduled workflows is once every 5 minutes.
        if diff < 60.0 * 5.0 {
            self.base.report_id(
                "cron-too-frequent",
                spec.pos,
                format!(
                    "scheduled job runs too frequently. it runs once per {} seconds. the shortest interval is once every 5 minutes",
                    go_format_float(diff)
                ),
            );
        }
    }

    /// <https://docs.github.com/en/actions/reference/workflows-and-actions/workflow-syntax#onschedule>
    fn check_timezone(&mut self, tz: &Str) {
        // `time.LoadLocation` accepts special values "", "UTC", and "Local" but they are not correct IANA timezone
        // names.
        let ok = !tz.value.is_empty()
            && !go_equal_fold(&tz.value, "utc")
            && !go_equal_fold(&tz.value, "local")
            && load_location(&tz.value).is_ok();
        if !ok {
            self.base.report_id(
                "invalid-timezone",
                tz.pos,
                format!(
                    "invalid timezone {} in schedule event. it must be a valid IANA timezone name",
                    go_quote(&tz.value)
                ),
            );
        }
    }

    fn filter_not_available(&mut self, pos: Pos, filter: &str, hook: &str, available: &[&str]) {
        let e = if available.len() < 2 { "event" } else { "events" };
        self.base.report_id(
            "invalid-event-filter",
            pos,
            format!(
                "{} filter is not available for {hook} event. it is only for {} {e}",
                go_quote(filter),
                available.join(", ")
            ),
        );
    }

    fn check_exclusive_filters(
        &mut self,
        filter: Option<&WebhookEventFilter>,
        ignore: Option<&WebhookEventFilter>,
        hook: &str,
        available: &[&str],
    ) {
        let filter = filter.filter(|f| !f.is_empty());
        let ignore = ignore.filter(|f| !f.is_empty());
        if available.contains(&hook) {
            if let (Some(filter), Some(ignore)) = (filter, ignore) {
                let mut p = filter.name.pos;
                if p.is_before(&ignore.name.pos) {
                    p = ignore.name.pos;
                }
                self.base.report_id(
                    "invalid-event-filter",
                    p,
                    format!(
                        "both {} and {} filters cannot be used for the same event {}. note: use '!' to negate patterns",
                        go_quote(&filter.name.value),
                        go_quote(&ignore.name.value),
                        go_quote(hook)
                    ),
                );
            }
        } else {
            if let Some(f) = filter {
                self.filter_not_available(f.name.pos, &f.name.value, hook, available);
            }
            if let Some(f) = ignore {
                self.filter_not_available(f.name.pos, &f.name.value, hook, available);
            }
        }
    }

    /// <https://docs.github.com/en/actions/reference/workflows-and-actions/events-that-trigger-workflows#webhook-events>
    fn check_webhook_event(&mut self, event: &WebhookEvent) {
        let hook = event.hook.value.as_str();

        let Some(types) = webhook(hook) else {
            let why = legacy_event(hook).map(|w| format!(". {w}")).unwrap_or_default();
            self.base.report_id(
                "unknown-event",
                event.pos,
                format!(
                    "unknown Webhook event {}{why}. see https://docs.github.com/en/actions/reference/workflows-and-actions/events-that-trigger-workflows#webhook-events for list of all Webhook event names",
                    go_quote(hook)
                ),
            );
            return;
        };

        self.check_types(&event.hook, event.types.as_deref().unwrap_or_default(), types.types.unwrap_or_default());

        let workflows = event.workflows.as_ref().map_or(0, |w| w.len());
        if hook == "workflow_run" {
            if workflows == 0 {
                self.base.report_id(
                    "invalid-event-config",
                    event.pos,
                    "no workflow is configured for \"workflow_run\" event",
                );
            }
        } else if workflows != 0 {
            self.base.report_id(
                "invalid-event-config",
                event.pos,
                format!(
                    "\"workflows\" cannot be configured for {} event. it is only for workflow_run event",
                    go_quote(hook)
                ),
            );
        }

        // Some filters are available with specific events and exclusive
        // - on.merge_group.<branches|branches-ignore>
        // - on.<push|pull_request|pull_request_target>.<paths|paths-ignore>
        // - on.push.<branches|tags|branches-ignore|tags-ignore>
        // - on.<pull_request|pull_request_target>.<branches|branches-ignore>
        // - on.workflow_run.<branches|branches-ignore>
        self.check_exclusive_filters(
            event.paths.as_ref(),
            event.paths_ignore.as_ref(),
            hook,
            &["push", "pull_request", "pull_request_target"],
        );
        self.check_exclusive_filters(
            event.branches.as_ref(),
            event.branches_ignore.as_ref(),
            hook,
            &["merge_group", "push", "pull_request", "pull_request_target", "workflow_run"],
        );
        self.check_exclusive_filters(event.tags.as_ref(), event.tags_ignore.as_ref(), hook, &["push"]);
    }

    fn check_types(&mut self, hook: &Str, types: &[Str], expected: &[&str]) {
        if expected.is_empty() && !types.is_empty() {
            self.base.report_id(
                "invalid-event-config",
                hook.pos,
                format!("\"types\" cannot be specified for {} Webhook event", go_quote(&hook.value)),
            );
            return;
        }

        for ty in types {
            if !expected.contains(&ty.value.as_str()) {
                self.base.report_id(
                    "invalid-activity-type",
                    ty.pos,
                    format!(
                        "invalid activity type {} for {} Webhook event. available types are {}",
                        go_quote(&ty.value),
                        go_quote(&hook.value),
                        sorted_quotes(expected)
                    ),
                );
            }
        }
    }

    /// <https://docs.github.com/en/actions/learn-github-actions/reusing-workflows>
    fn check_workflow_call_event(&mut self, event: &WorkflowCallEvent) {
        for i in event.inputs.iter().flatten() {
            let Some(default) = &i.default else { continue };
            // ${{ }} is available in the default value
            if !default.contains_expression() {
                match i.ty {
                    WorkflowCallEventInputType::Number => {
                        if let Err(err) = go_parse_float(&default.value) {
                            self.base.report_id(
                                "invalid-workflow-call-input",
                                default.pos,
                                format!(
                                    "input of workflow_call event {} is typed as number but its default value {} cannot be parsed as a float number: {err}",
                                    go_quote(&i.name.value),
                                    go_quote(&default.value)
                                ),
                            );
                        }
                    }
                    WorkflowCallEventInputType::Boolean => {
                        let d = go_to_lower(&default.value);
                        if d != "true" && d != "false" {
                            self.base.report_id(
                                "invalid-workflow-call-input",
                                default.pos,
                                format!(
                                    "input of workflow_call event {} is typed as boolean. its default value must be true or false but got {}",
                                    go_quote(&i.name.value),
                                    go_quote(&default.value)
                                ),
                            );
                        }
                    }
                    _ => {}
                }
            }
            if i.is_required() {
                self.base.report_id(
                    "invalid-workflow-call-input",
                    default.pos,
                    format!(
                        "input {} of workflow_call event has the default value {}, but it is also required. if an input is marked as required, its default value will never be used",
                        go_quote(&i.name.value),
                        go_quote(&default.value)
                    ),
                );
            }
        }
    }

    /// <https://docs.github.com/en/actions/learn-github-actions/workflow-syntax-for-github-actions#onworkflow_dispatchinputs>
    fn check_workflow_dispatch_event(&mut self, event: &WorkflowDispatchEvent) {
        let inputs = event.inputs.as_ref();
        for (n, i) in inputs.into_iter().flatten() {
            let options = i.options.as_deref().unwrap_or_default();
            if i.ty == WorkflowDispatchEventInputType::Choice {
                if options.is_empty() {
                    self.base.report_id(
                        "invalid-workflow-dispatch-input",
                        i.name.pos,
                        format!("input type of {} is \"choice\" but \"options\" is not set", go_quote(n)),
                    );
                    continue;
                }
                let mut seen = HashSet::with_capacity(options.len());
                for o in options {
                    if !seen.insert(o.value.as_str()) {
                        self.base.report_id(
                            "invalid-workflow-dispatch-input",
                            o.pos,
                            format!("option {} is duplicated in options of {} input", go_quote(&o.value), go_quote(n)),
                        );
                    }
                }
                if let Some(d) = &i.default
                    && !seen.contains(d.value.as_str())
                {
                    let all: Vec<&str> = options.iter().map(|o| o.value.as_str()).collect();
                    self.base.report_id(
                        "invalid-workflow-dispatch-input",
                        d.pos,
                        format!(
                            "default value {} of {} input is not included in its options {}",
                            go_quote(&d.value),
                            go_quote(n),
                            quotes(&all)
                        ),
                    );
                }
            } else {
                if !options.is_empty() {
                    self.base.report_id(
                        "invalid-workflow-dispatch-input",
                        i.name.pos,
                        format!(
                            "\"options\" can not be set to {} input because its input type is not \"choice\"",
                            go_quote(n)
                        ),
                    );
                }
                let Some(d) = &i.default else { continue };
                match i.ty {
                    WorkflowDispatchEventInputType::Number => {
                        if let Err(err) = go_parse_float(&d.value) {
                            self.base.report_id(
                                "invalid-workflow-dispatch-input",
                                d.pos,
                                format!(
                                    "type of {} input is \"number\" but its default value {} cannot be parsed as a float number: {err}",
                                    go_quote(&i.name.value),
                                    go_quote(&d.value)
                                ),
                            );
                        }
                    }
                    WorkflowDispatchEventInputType::Boolean => {
                        let v = go_to_lower(&d.value);
                        if v != "true" && v != "false" {
                            self.base.report_id(
                                "invalid-workflow-dispatch-input",
                                d.pos,
                                format!(
                                    "type of {} input is \"boolean\". its default value {} must be \"true\" or \"false\"",
                                    go_quote(n),
                                    go_quote(&d.value)
                                ),
                            );
                        }
                    }
                    _ => {}
                }
            }
        }
        // Maximum number of inputs is 25
        // https://docs.github.com/en/actions/using-workflows/events-that-trigger-workflows#providing-inputs
        // https://github.blog/changelog/2025-12-04-actions-workflow-dispatch-workflows-now-support-25-inputs
        let count = inputs.map_or(0, |m| m.len());
        if count > 25 {
            self.base.report_id(
                "invalid-workflow-dispatch-input",
                event.pos,
                format!(
                    "maximum number of inputs for \"workflow_dispatch\" event is 25 but {count} inputs are provided. see https://docs.github.com/en/actions/using-workflows/events-that-trigger-workflows#providing-inputs"
                ),
            );
        }
    }

    /// <https://docs.github.com/en/actions/reference/workflows-and-actions/events-that-trigger-workflows#image_version_ready>
    fn check_image_version_event(&mut self, event: &ImageVersionEvent) {
        let hook = Str { value: "image_version".to_string(), pos: event.pos, ..Default::default() };
        let expected = webhook("image_version").and_then(|w| w.types).unwrap_or_default();
        self.check_types(&hook, event.types.as_deref().unwrap_or_default(), expected);
    }
}

impl Default for RuleEvents {
    fn default() -> RuleEvents {
        RuleEvents::new()
    }
}

impl Pass for RuleEvents {
    fn visit_workflow_pre(&mut self, n: &Workflow) -> VisitResult {
        for e in n.on.iter().flatten() {
            self.check_event(e);
        }
        Ok(())
    }
}

impl Rule for RuleEvents {
    fn base(&self) -> &RuleBase {
        &self.base
    }
    fn base_mut(&mut self) -> &mut RuleBase {
        &mut self.base
    }
}

/// The factory of the rule, which `rule::PORTED` lists.
pub static FACTORY: RuleFactory = RuleFactory {
    name: "events",
    ids: &[
        "cron-too-frequent",
        "invalid-activity-type",
        "invalid-cron",
        "invalid-event-config",
        "invalid-event-filter",
        "invalid-timezone",
        "invalid-workflow-call-input",
        "invalid-workflow-dispatch-input",
        "unknown-event",
    ],
    action: ActionScope::NotApplicable,
    action_except: &[],
    new: |_env| vec![Box::new(RuleEvents::new())],
};
