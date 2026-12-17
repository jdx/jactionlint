//! The interface of the rules (rule.go) and their registry (the factories of rule_registry.go and the action scopes
//! of rule_action_scope.go).
//!
//! A rule is a [`Pass`] over the syntax tree of one file which collects findings in its [`RuleBase`]. The linter
//! creates the rules of each file anew with the [`RuleFactory`] of every rule implementation, in the order of
//! [`factories`]. The metadata of each rule ID (level, profile, group, options) is in
//! [`arbitre_config::registry`]; a factory lists the IDs it reports in [`RuleFactory::ids`].

use std::collections::BTreeSet;
use std::sync::{Arc, Mutex, OnceLock};
use std::time::SystemTime;

use arbitre_config::Config;
use arbitre_config::registry::rule_factory_order;
use arbitre_core::{Error, Fix, NoFix};
use arbitre_workflow::ast::Pos;
use arbitre_workflow::graph::CallGraph;

use crate::pass::{DebugLog, Pass};
use crate::support::action_metadata::LocalActionsCache;
use crate::support::reusable_workflow::LocalReusableWorkflowCache;

/// The state every rule has (`RuleBase`): its name and description, the findings it reported, the configuration and
/// the debug log. A rule embeds it and returns it from [`Rule::base`] and [`Rule::base_mut`].
#[derive(Default)]
pub struct RuleBase {
    name: &'static str,
    desc: &'static str,
    errs: Vec<Error>,
    dbg: Option<DebugLog>,
    config: Option<Arc<Config>>,
}

impl RuleBase {
    /// `NewRuleBase`: the name is the kind of the findings, usually the name of the factory.
    pub fn new(name: &'static str, desc: &'static str) -> RuleBase {
        RuleBase { name, desc, ..Default::default() }
    }

    /// `Error`: a finding at the position whose ID is the name of the rule.
    pub fn error(&mut self, pos: Pos, msg: impl Into<String>) {
        self.report_id(self.name, pos, msg);
    }

    /// `ReportID` (and `ReportIDf` with `format!`): a finding with the stable rule ID. One rule can report several IDs.
    pub fn report_id(&mut self, id: &str, pos: Pos, msg: impl Into<String>) {
        self.errs.push(Error::new(self.name, id, pos.line, pos.col, msg));
    }

    /// `ReportRange`: like [`RuleBase::report_id`], with the end of the region, which is exclusive (the position just
    /// after its last character).
    pub fn report_range(&mut self, id: &str, pos: Pos, end: Pos, msg: impl Into<String>) {
        let mut e = Error::new(self.name, id, pos.line, pos.col, msg);
        e.end_line = end.line;
        e.end_column = end.col;
        self.errs.push(e);
    }

    /// `errorIDAt` (rule_run_context.go): a finding whose kind is its ID instead of the name of the rule. It returns
    /// the finding so that the caller can set its end (`end_line` and `end_column`, Go's `endAt`) or a fix.
    pub fn error_id_at(&mut self, id: &str, pos: Pos, msg: impl Into<String>) -> &mut Error {
        self.errs.push(Error::new(id, id, pos.line, pos.col, msg));
        self.errs.last_mut().expect("a finding was just added")
    }

    /// `reportWithFix` (rule_batch_a_util.go): [`RuleBase::report_id`] with an automatic fix.
    pub fn report_with_fix(&mut self, id: &str, pos: Pos, msg: impl Into<String>, fix: Option<Fix>) {
        self.report_id(id, pos, msg);
        self.errs.last_mut().expect("a finding was just added").fix = fix;
    }

    /// `noFixLast` (rule_batch_a_util.go): why the rule has no fix for the finding it reported last, so that a
    /// finding whose fix is unavailable can be told from advice only. It is for the findings of a rule which can fix
    /// others.
    pub fn no_fix_last(&mut self, why: NoFix) {
        if let Some(e) = self.errs.last_mut() {
            e.no_fix = Some(why);
        }
    }

    /// `pedantic` (audit_pedantic.go): whether the pedantic checks of the audit with the ID run, with the
    /// configuration of the file. False without a configuration.
    pub fn pedantic(&self, id: &str) -> bool {
        self.config().is_some_and(|c| c.audit_pedantic(id))
    }

    /// Adds a finding which the rule built itself (with a fix, for example). Its kind is set to the name of the rule.
    pub fn push(&mut self, mut e: Error) {
        e.kind = self.name.to_string();
        self.errs.push(e);
    }

    /// `Debug`: writes a line to the debug log, prefixed with the name of the rule. Nothing happens without
    /// `--debug`, so callers build the message only when [`RuleBase::debug_enabled`] says so if it is costly.
    pub fn debug(&self, msg: &str) {
        if let Some(d) = &self.dbg {
            d(&format!("[{}] {msg}\n", self.name));
        }
    }

    pub fn debug_enabled(&self) -> bool {
        self.dbg.is_some()
    }

    /// `Errs`: the findings reported so far.
    pub fn errs(&self) -> &[Error] {
        &self.errs
    }

    /// The findings reported so far, to change one of them (to attach a fix, for example).
    pub fn errs_mut(&mut self) -> &mut [Error] {
        &mut self.errs
    }

    /// The findings, which the rule hands over to the linter after the traversal.
    pub fn take_errs(&mut self) -> Vec<Error> {
        std::mem::take(&mut self.errs)
    }

    pub fn name(&self) -> &'static str {
        self.name
    }

    pub fn description(&self) -> &'static str {
        self.desc
    }

    /// `EnableDebug`.
    pub fn enable_debug(&mut self, log: Option<DebugLog>) {
        self.dbg = log;
    }

    /// `SetConfig`: the configuration of the file. Rules behave as with the default configuration without one.
    pub fn set_config(&mut self, cfg: Arc<Config>) {
        self.config = Some(cfg);
    }

    /// `Config`: the configuration given with [`RuleBase::set_config`], if any.
    pub fn config(&self) -> Option<&Config> {
        self.config.as_deref()
    }
}

/// A rule (`Rule`): a pass over the syntax tree which reports findings into its [`RuleBase`].
pub trait Rule: Pass {
    fn base(&self) -> &RuleBase;
    fn base_mut(&mut self) -> &mut RuleBase;

    /// `sharedErrs`: the findings about a thing which many files share (a local action with a broken metadata file),
    /// of which the linter keeps only the first in the order of the files. Most rules have none.
    fn shared_errs(&self) -> Vec<Error> {
        Vec::new()
    }
}

/// Whether a rule applies to the metadata of an action (action.yml) and how (`actionScope`). The steps of a composite
/// action are checked like the steps of a job, but the triggers, permissions, runners and settings of a job belong
/// to the workflow which calls the action.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum ActionScope {
    /// The rule is about something an action does not have, or that only the caller decides. It does not run for
    /// action.yml files.
    NotApplicable,
    /// The rule checks the steps (or other parts of the metadata) of an action as it checks a workflow.
    Applies,
    /// The rule applies, and its result depends on the events of the workflows which call the action (see
    /// `ActionCallers`).
    CallerDependent,
}

/// What a factory needs to create the rules for one file (`RuleEnv`). The linter fills it for each file.
pub struct RuleEnv<'a> {
    /// The path of the file as it is shown, relative to the working directory when possible.
    pub path: &'a str,
    /// The content of the file. A rule which attaches a fix needs it to turn positions into byte offsets.
    pub src: &'a [u8],
    /// The file is the metadata of an action (action.yml).
    pub action: bool,
    /// The root of the repository of the file, if it is in one.
    pub project_root: Option<&'a str>,
    /// The call graph of the repository, if the file is in one.
    pub graph: Option<&'a CallGraph>,
    /// The configuration of the file; `None` behaves as the default configuration.
    pub config: Option<Arc<Config>>,
    /// The working directory of the linter.
    pub cwd: &'a str,
    /// `LinterOptions.Now`; `None` is the clock.
    pub now: Option<SystemTime>,
    /// The rules whose factory could not create them for the file (a missing external command), see
    /// [`RuleEnv::skip`]. An ignore of such a rule is not unused, since the rule did not run.
    pub skipped: BTreeSet<String>,
    /// Passes which watch the syntax tree along with the rules but are no rules: they report nothing.
    pub observers: Vec<Box<dyn Pass>>,
    /// A configuration error which a factory found. The file is not checked and the run fails with it.
    pub err: Option<String>,
    /// The verbose log of the linter, if it is on.
    pub log: Option<&'a dyn Fn(&str)>,
    /// The verbose log as a value which a rule can keep, for what it logs during the visit ([`RuleEnv::skip_later`]).
    /// The linter sets it with `log`.
    pub verbose_log: Option<DebugLog>,
    /// The rules which learned during the visit that they could not check the file ([`RuleEnv::skip_later`]). The
    /// linter adds them to `skipped` after the visit.
    pub late_skipped: Arc<Mutex<BTreeSet<String>>>,
    /// `localActions`: the metadata of the local actions of the repository, shared by the files of a run. A file
    /// outside of a repository has a null cache, which finds nothing.
    pub local_actions: Arc<LocalActionsCache>,
    /// The workflows of the repository as they are on the disk, set only when the configuration declares
    /// "required-checks" (`checkWorkflows`).
    pub check_workflows: Option<Arc<crate::rules::required_checks::CheckWorkflowFiles>>,
    /// The path of the file relative to the root of the repository, empty when GitHub does not run the file as a
    /// workflow. It is set with `check_workflows` (`checkRel`).
    pub check_rel: String,
    /// `localReusableWorkflows`: the metadata of the local reusable workflows of the repository, shared by the files
    /// of a run. A file outside of a repository has a null cache, which finds nothing.
    pub local_reusable_workflows: Arc<LocalReusableWorkflowCache>,
    /// The external commands of the run: shellcheck, pyflakes, ruff and node, with their tracking.
    pub external: crate::external::ExternalEnv,
    /// The Actions lock file of the repository, if it has one (`actionsLock`).
    pub actions_lock: Option<Arc<arbitre_dependabot::ActionsLock>>,
    /// The workflows which run the action, for the Actions lock file, when the file is an action (`lockWorkflows`).
    pub lock_workflows: Vec<String>,
    /// `online`: the session of the online checks, `None` unless they are on for the file.
    pub online: Option<Arc<arbitre_github::OnlineSession>>,
    /// The debug log of the linter (`--debug`), which the rules get with `enable_debug` after they are created. A
    /// factory gives it to what the rule creates and logs through ([`RuleEnv::rule_debug`]), as v2 hands over the
    /// method value `r.Debug`.
    pub debug: Option<DebugLog>,
    /// The factory being run.
    name: &'static str,
}

impl<'a> RuleEnv<'a> {
    pub fn new(path: &'a str, src: &'a [u8], cwd: &'a str) -> RuleEnv<'a> {
        RuleEnv {
            path,
            src,
            action: false,
            project_root: None,
            graph: None,
            config: None,
            cwd,
            now: None,
            skipped: BTreeSet::new(),
            observers: Vec::new(),
            err: None,
            log: None,
            verbose_log: None,
            late_skipped: Arc::default(),
            local_actions: Arc::new(LocalActionsCache::null(None)),
            check_workflows: None,
            check_rel: String::new(),
            local_reusable_workflows: Arc::new(LocalReusableWorkflowCache::null(None)),
            external: Default::default(),
            actions_lock: None,
            lock_workflows: Vec::new(),
            online: None,
            debug: None,
            name: "",
        }
    }

    /// `r.Debug` of the rule being created, for what its factory creates: the lines are prefixed with the name of
    /// the rule, as [`RuleBase::debug`] does. `None` without `--debug`.
    pub fn rule_debug(&self) -> Option<DebugLog> {
        let d = self.debug.clone()?;
        let name = self.name;
        Some(Arc::new(move |msg: &str| d(&format!("[{name}] {msg}\n"))))
    }

    /// `repository`: "owner/repo" of the repository of the file being linted: GITHUB_REPOSITORY, which GitHub
    /// Actions sets for every job, or else the url of the remote "origin" of the clone. It is empty when neither
    /// names a repository.
    pub fn repository(&self) -> String {
        crate::support::github::repository_of(self.project_root)
    }

    /// `Now`: the current time, which a rule that depends on a date reads.
    pub fn now(&self) -> SystemTime {
        self.now.unwrap_or_else(SystemTime::now)
    }

    /// `Skip`: the rule being created is disabled for the reason (an external command is missing, for example).
    /// The factory then returns no rule.
    pub fn skip(&mut self, reason: &str) {
        self.skipped.insert(self.name.to_string());
        if let Some(log) = self.log {
            log(&format!("Rule \"{}\" was disabled: {reason}", self.name));
        }
    }

    /// `skipLater`: a function which marks the rule of the factory being run as skipped, like [`RuleEnv::skip`], for a
    /// rule that learns only during the visit that it cannot check the file. The linter reads the skipped rules after
    /// the visit.
    pub fn skip_later(&self) -> SkipLater {
        let (skipped, name, log) = (self.late_skipped.clone(), self.name, self.verbose_log.clone());
        Arc::new(move |reason: &str| {
            skipped.lock().unwrap_or_else(|e| e.into_inner()).insert(name.to_string());
            if let Some(log) = &log {
                log(&format!("Rule \"{name}\" was disabled: {reason}"));
            }
        })
    }

    /// `observe`: a pass which visits the syntax tree along with the rules without being one of them.
    pub fn observe(&mut self, p: Box<dyn Pass>) {
        self.observers.push(p);
    }
}

/// The function of [`RuleEnv::skip_later`], which a rule keeps and calls with the reason.
pub type SkipLater = Arc<dyn Fn(&str) + Send + Sync>;

/// The constructor of one rule implementation (`ruleFactory` with its entry of `actionRuleScope`).
pub struct RuleFactory {
    /// The name of the rule: the kind of its findings and the key of the order of the rules.
    pub name: &'static str,
    /// The rule IDs the rule reports. Each must be in the registry of arbitre-config.
    pub ids: &'static [&'static str],
    /// How the rule treats action.yml files.
    pub action: ActionScope,
    /// The IDs of the rule which are not reported for action.yml files although the rule runs for them.
    pub action_except: &'static [&'static str],
    /// Creates the rules for one file. It returns nothing when the rule is not needed for the file.
    pub new: fn(&mut RuleEnv<'_>) -> Vec<Box<dyn Rule>>,
}

impl RuleFactory {
    /// `runsOnActions`.
    pub fn runs_on_actions(&self) -> bool {
        self.action != ActionScope::NotApplicable
    }

    /// `dropsOnActions`: the ID is not reported for action.yml files.
    pub fn drops_on_actions(&self, id: &str) -> bool {
        self.action_except.contains(&id)
    }
}

/// The kind of the findings of the parsers of workflows and actions, which the linter reports with those of the rules.
pub const SYNTAX_CHECK_KIND: &str = arbitre_workflow::parse::SYNTAX_CHECK_KIND;

/// The rule IDs which the parsers of workflows and actions report.
pub const SYNTAX_CHECK_IDS: &[&str] = &[
    "action-syntax",
    "duplicate-key",
    "merge-key",
    "recursive-alias",
    "unused-anchor",
    "workflow-syntax",
    "yaml-syntax",
];

/// The rule factories which are ported, in any order. [`factories`] sorts them. Add the `FACTORY` of a rule here
/// when it is ported (docs/rust-port.md, "How to port a rule").
static PORTED: &[&RuleFactory] = &[
    &crate::rules::action::FACTORY,
    &crate::rules::action_input_dependencies::FACTORY,
    &crate::rules::actions_lock::FACTORY,
    &crate::rules::action_release_cooldown::FACTORY,
    &crate::rules::adhoc_packages::FACTORY,
    &crate::rules::agentic_actions::FACTORY,
    &crate::rules::anonymous_definition::FACTORY,
    &crate::rules::archived_uses::FACTORY,
    &crate::rules::argument_injection::FACTORY,
    &crate::rules::artipacked::FACTORY,
    &crate::rules::bot_conditions::FACTORY,
    &crate::rules::branch_filter::FACTORY,
    &crate::rules::cache_poisoning::FACTORY,
    &crate::rules::checkout_static_credentials::FACTORY,
    &crate::rules::command_injection::FACTORY,
    &crate::rules::comment_trigger_authorization::FACTORY,
    &crate::rules::concurrency_cancels_prs::FACTORY,
    &crate::rules::concurrency_cancels_release::FACTORY,
    &crate::rules::concurrency_deadlock::FACTORY,
    &crate::rules::concurrency_limits::FACTORY,
    &crate::rules::continue_on_error::FACTORY,
    &crate::rules::credentials::FACTORY,
    &crate::rules::dangerous_triggers::FACTORY,
    &crate::rules::deprecated_commands::FACTORY,
    &crate::rules::deprecated_node_runtime::FACTORY,
    &crate::rules::deprecated_runner_label::FACTORY,
    &crate::rules::duplicate_triggers::FACTORY,
    &crate::rules::env_var::FACTORY,
    &crate::rules::environment_file_redirect::FACTORY,
    &crate::rules::event_name_never_received::FACTORY,
    &crate::rules::events::FACTORY,
    &crate::rules::excessive_permissions::FACTORY,
    &crate::rules::expression::FACTORY,
    &crate::rules::expression_delimiters::FACTORY,
    &crate::rules::fail_fast_action_inputs::FACTORY,
    &crate::rules::forbidden_uses::FACTORY,
    &crate::rules::gate_job_skipped_on_failure::FACTORY,
    &crate::rules::gh_without_token::FACTORY,
    &crate::rules::github_app::FACTORY,
    &crate::rules::github_env::FACTORY,
    &crate::rules::github_script_syntax::FACTORY,
    &crate::rules::glob::FACTORY,
    &crate::rules::id::FACTORY,
    &crate::rules::if_cond::FACTORY,
    &crate::rules::impostor_commit::FACTORY,
    &crate::rules::insecure_commands::FACTORY,
    &crate::rules::insecure_ssh_keyscan::FACTORY,
    &crate::rules::insecure_url_scheme::FACTORY,
    &crate::rules::insufficient_permissions::FACTORY,
    &crate::rules::job_needs::FACTORY,
    &crate::rules::known_vulnerable_actions::FACTORY,
    &crate::rules::local_action_checkout::FACTORY,
    &crate::rules::macos_gnu_flags::FACTORY,
    &crate::rules::matrix::FACTORY,
    &crate::rules::misfeature::FACTORY,
    &crate::rules::missing_version_comment::FACTORY,
    &crate::rules::multiline_plain_run::FACTORY,
    &crate::rules::mutable_runner_label::FACTORY,
    &crate::rules::obfuscation::FACTORY,
    &crate::rules::output_clobbering::FACTORY,
    &crate::rules::overprovisioned_secrets::FACTORY,
    &crate::rules::parallel_steps::FACTORY,
    &crate::rules::paths_filter::FACTORY,
    &crate::rules::permissions::FACTORY,
    &crate::rules::pipeline_without_pipefail::FACTORY,
    &crate::rules::pyflakes::FACTORY,
    &crate::rules::ref_confusion::FACTORY,
    &crate::rules::ref_version_mismatch::FACTORY,
    &crate::rules::repojacking::FACTORY,
    &crate::rules::require_permissions::FACTORY,
    &crate::rules::required_actions::FACTORY,
    &crate::rules::run_policy::FACTORY,
    &crate::rules::runner_label::FACTORY,
    &crate::rules::secrets_inherit::FACTORY,
    &crate::rules::secrets_outside_env::FACTORY,
    &crate::rules::self_hosted_runner::FACTORY,
    &crate::rules::self_repository::FACTORY,
    &crate::rules::shell_name::FACTORY,
    &crate::rules::shell_syntax::FACTORY,
    &crate::rules::shellcheck::FACTORY,
    &crate::rules::stale_action_refs::FACTORY,
    &crate::rules::superfluous_actions::FACTORY,
    &crate::rules::timeout_check::FACTORY,
    &crate::rules::typosquat_uses::FACTORY,
    &crate::rules::ubuntu_slim_limits::FACTORY,
    &crate::rules::undocumented_permissions::FACTORY,
    &crate::rules::unlocked_install::FACTORY,
    &crate::rules::unpinnable_action::FACTORY,
    &crate::rules::unpinned_images::FACTORY,
    &crate::rules::unpinned_tools::FACTORY,
    &crate::rules::skipped_required_check::FACTORY,
    &crate::rules::unreachable_required_check::FACTORY,
    &crate::rules::unredacted_secrets::FACTORY,
    &crate::rules::unsound_contains::FACTORY,
    &crate::rules::unsound_prefix_match::FACTORY,
    &crate::rules::untrusted_artifact::FACTORY,
    &crate::rules::untrusted_checkout::FACTORY,
    &crate::rules::unused_job_output::FACTORY,
    &crate::rules::unused_needs::FACTORY,
    &crate::rules::unused_workflow_input::FACTORY,
    &crate::rules::unused_workflow_secret::FACTORY,
    &crate::rules::unverified_download::FACTORY,
    &crate::rules::use_trusted_publishing::FACTORY,
    &crate::rules::workflow_call::FACTORY,
    &crate::rules::workflow_run::FACTORY,
    &crate::rules::workflow_secret_scope::FACTORY,
];

/// A rule which reads the bytes of every file the linter checks instead of the syntax tree (`sourceRule` of
/// rule_invisible_characters.go): it also checks files which do not parse, comments and keys, in workflows, actions
/// and Dependabot configurations. A rule which the configuration turns off reports nothing.
pub struct SourceRule {
    /// The name of the rule, the kind of its findings.
    pub name: &'static str,
    /// The rule IDs it reports. Each must be in the registry of arbitre-config.
    pub ids: &'static [&'static str],
    /// Checks the content of a file with its configuration.
    pub check: fn(&[u8], &Config) -> Vec<Error>,
}

/// The source rules (`sourceRules`), in the order they run.
static SOURCE_RULES: &[&SourceRule] = &[&crate::rules::invisible_characters::SOURCE_RULE];

/// `checkSourceRules`: the findings of the source rules for the content of a file.
pub fn check_source_rules(src: &[u8], cfg: &Config) -> Vec<Error> {
    SOURCE_RULES.iter().flat_map(|r| (r.check)(src, cfg)).collect()
}

/// The rule factories in the order the rules run (`ruleFactories`): `legacyRuleOrder`, then by name. The order
/// decides which of two findings at the same position comes first.
pub fn factories() -> &'static [&'static RuleFactory] {
    static SORTED: OnceLock<Vec<&'static RuleFactory>> = OnceLock::new();
    SORTED.get_or_init(|| {
        let mut v = PORTED.to_vec();
        v.sort_by(|a, b| rule_factory_order(a.name, b.name));
        v
    })
}

/// `newBuiltinRules`: the rules for one file. A factory which cannot create its rule calls [`RuleEnv::skip`].
pub fn new_builtin_rules(env: &mut RuleEnv<'_>) -> Vec<(&'static RuleFactory, Box<dyn Rule>)> {
    let mut rules = Vec::new();
    for f in factories() {
        env.name = f.name;
        if env.action && !f.runs_on_actions() {
            continue;
        }
        for r in (f.new)(env) {
            rules.push((*f, r));
        }
    }
    rules
}

/// The kinds of the findings which the port reports like v2: the kind of the parsers, the names of the ported
/// rules and their IDs (a finding of `errorIDAt` has the kind of its ID, and action-input-dependencies reports
/// `missing-action-input` of the rule action). The golden tests compare the findings of these kinds.
pub fn ported_kinds() -> BTreeSet<&'static str> {
    let mut s: BTreeSet<&'static str> = factories().iter().map(|f| f.name).collect();
    s.extend(crate::dependabot::factories().iter().map(|f| f.name));
    s.extend(ported_rule_ids());
    s.extend(SOURCE_RULES.iter().map(|r| r.name));
    s.insert(SYNTAX_CHECK_KIND);
    s
}

/// The rule IDs which the parsers and the ported rules report.
pub fn ported_rule_ids() -> BTreeSet<&'static str> {
    let mut s: BTreeSet<&'static str> = SYNTAX_CHECK_IDS.iter().copied().collect();
    for f in factories() {
        s.extend(f.ids.iter().copied());
    }
    for r in SOURCE_RULES {
        s.extend(r.ids.iter().copied());
    }
    s.insert(arbitre_dependabot::DEPENDABOT_SYNTAX_ID);
    for f in crate::dependabot::factories() {
        s.extend(f.ids.iter().copied());
    }
    s
}

#[cfg(test)]
mod tests {
    use super::*;
    use arbitre_config::registry::lookup_rule;

    #[test]
    fn factories_are_unique_and_their_ids_are_registered() {
        let mut names = BTreeSet::new();
        let mut ids = BTreeSet::new();
        for f in factories() {
            assert!(names.insert(f.name), "factory {:?} is registered twice", f.name);
            assert!(!f.ids.is_empty(), "factory {:?} reports no ID", f.name);
            for id in f.ids {
                assert!(lookup_rule(id).is_some(), "{id:?} of {:?} is not in the registry", f.name);
                assert!(ids.insert(*id), "{id:?} is reported by two factories");
            }
            for id in f.action_except {
                assert!(f.ids.contains(id), "{id:?} of the action exceptions of {:?} is not its ID", f.name);
            }
        }
        for r in SOURCE_RULES {
            assert!(names.insert(r.name), "source rule {:?} is registered twice", r.name);
            for id in r.ids {
                assert!(lookup_rule(id).is_some(), "{id:?} of {:?} is not in the registry", r.name);
                assert!(ids.insert(*id), "{id:?} is reported by two rules");
            }
        }
        for id in SYNTAX_CHECK_IDS {
            assert!(lookup_rule(id).is_some(), "{id:?}");
        }
    }

    #[test]
    fn skip_later_marks_the_rule_and_logs_the_reason() {
        let lines = Arc::new(Mutex::new(Vec::new()));
        let mut env = RuleEnv::new("ci.yaml", b"", "");
        let l = lines.clone();
        env.verbose_log = Some(Arc::new(move |s: &str| l.lock().unwrap().push(s.to_string())));
        env.name = "some-rule";
        let skip = env.skip_later();
        assert!(env.late_skipped.lock().unwrap().is_empty(), "the rule is not skipped before the call");
        skip("a reason");
        assert_eq!(*env.late_skipped.lock().unwrap(), BTreeSet::from(["some-rule".to_string()]));
        assert_eq!(*lines.lock().unwrap(), ["Rule \"some-rule\" was disabled: a reason"]);
    }
}
