//! The port of rule_unsound_prefix_match.go: an account, an owner or a repository identified by a part of its name.

use std::collections::HashSet;

use jactionlint_core::gofmt::{go_equal_fold, go_quote, go_to_lower};
use jactionlint_expr::{CompareOpKind, ExprNode, LogicalOpKind, visit_expr_node};
use jactionlint_workflow::ast::{Container, Permissions, Pos, Str, Workflow};

use super::bot_conditions::{bot_conditions_silent, bot_literal, deref_path, spoofable_actor};
use super::triggers_util::{config_or_default, config_rule_enabled};
use crate::pass::{Pass, VisitResult};
use crate::rule::{ActionScope, Rule, RuleBase, RuleFactory};
use crate::support::helpers::quote;
use crate::support::sites::{ExprOccurrence, ExprSite, scan_expressions, workflow_expr_sites};

/// `RuleUnsoundPrefixMatch`: expressions which identify an account, an organization or a repository by a part of its
/// name. `startsWith(github.actor, 'jdx')` is also true for "jdx-evil", `endsWith(github.repository, '/mise')` for a
/// fork of any owner, and contains() for any name which has the text somewhere.
pub struct RuleUnsoundPrefixMatch {
    base: RuleBase,
    /// Also check the names of branches and tags.
    refs: bool,
    /// bot-conditions reports the comparisons with bot names in conditions.
    bot_condition_on: bool,
    /// bot-conditions reports them in the workflow being visited.
    bot_reports: bool,
}

/// `nameKind`: what a context property holds.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum NameKind {
    /// The login of an account or an organization.
    Owner,
    /// The full name of a repository, "owner/name".
    Repo,
    /// The name of a branch or a tag.
    Ref,
}

/// `identityContexts`: the properties which hold a name which decides who somebody is.
fn identity_context(name: &str) -> Option<NameKind> {
    Some(match name {
        "github.actor"
        | "github.triggering_actor"
        | "github.repository_owner"
        | "github.event.sender.login"
        | "github.event.repository.owner.login"
        | "github.event.organization.login"
        | "github.event.pull_request.user.login"
        | "github.event.pull_request.head.user.login"
        | "github.event.pull_request.head.repo.owner.login"
        | "github.event.pull_request.base.repo.owner.login"
        | "github.event.issue.user.login"
        | "github.event.comment.user.login"
        | "github.event.review.user.login"
        | "github.event.workflow_run.actor.login"
        | "github.event.workflow_run.triggering_actor.login"
        | "github.event.workflow_run.head_repository.owner.login" => NameKind::Owner,
        "github.repository"
        | "github.event.repository.full_name"
        | "github.event.pull_request.head.repo.full_name"
        | "github.event.pull_request.base.repo.full_name"
        | "github.event.workflow_run.head_repository.full_name" => NameKind::Repo,
        "github.ref"
        | "github.ref_name"
        | "github.head_ref"
        | "github.base_ref"
        | "github.event.pull_request.head.ref"
        | "github.event.pull_request.base.ref"
        | "github.event.workflow_run.head_branch" => NameKind::Ref,
        _ => return None,
    })
}

/// A string of the workflow. Go knows the strings of [`sensitive_contexts`] by their pointers; the port by their
/// position and value, as `workflow_expr_sites` does.
type StrKey = (Pos, String);

fn key(s: &Str) -> StrKey {
    (s.pos, s.value.clone())
}

/// `sensitiveContexts`: the strings of the workflow which hold what a trust decision selects: the runner, the
/// environment (and with it its secrets), the image and credentials of a container or a service, the permissions and
/// the secrets passed to a reusable workflow.
fn sensitive_contexts(w: &Workflow) -> HashSet<StrKey> {
    let mut set = HashSet::new();
    fn add(set: &mut HashSet<StrKey>, s: Option<&Str>) {
        if let Some(s) = s {
            set.insert(key(s));
        }
    }
    fn permissions(set: &mut HashSet<StrKey>, p: Option<&Permissions>) {
        let Some(p) = p else { return };
        add(set, p.all.as_ref());
        for sc in p.scopes.iter().flat_map(|m| m.values()) {
            add(set, Some(&sc.name));
            add(set, Some(&sc.value));
        }
    }
    fn container(set: &mut HashSet<StrKey>, c: Option<&Container>) {
        let Some(c) = c else { return };
        add(set, c.image.as_ref());
        if let Some(cr) = &c.credentials {
            add(set, cr.username.as_ref());
            add(set, cr.password.as_ref());
            add(set, cr.expression.as_ref());
        }
    }
    permissions(&mut set, w.permissions.as_ref());
    for j in w.jobs.iter().flat_map(|m| m.values()) {
        if let Some(r) = &j.runs_on {
            add(&mut set, r.labels_expr.as_ref());
            add(&mut set, r.group.as_ref());
            for l in r.labels.iter().flatten() {
                add(&mut set, Some(l));
            }
        }
        if let Some(e) = &j.environment {
            add(&mut set, e.name.as_ref());
            add(&mut set, e.url.as_ref());
        }
        permissions(&mut set, j.permissions.as_ref());
        container(&mut set, j.container.as_ref());
        if let Some(sv) = &j.services {
            add(&mut set, sv.expression.as_ref());
            for s in sv.value.iter().flat_map(|m| m.values()) {
                container(&mut set, Some(&s.container));
            }
        }
        if let Some(wc) = &j.workflow_call {
            for sec in wc.secrets.iter().flat_map(|m| m.values()) {
                add(&mut set, Some(&sec.value));
            }
        }
    }
    set
}

/// `sensitiveContext`: a name test in the site decides something which matters: the site is one of the
/// [`sensitive_contexts`], or the expression reads a secret or the token of the workflow.
fn sensitive_context(contexts: &HashSet<StrKey>, site: &ExprSite<'_>, root: &ExprNode) -> bool {
    if contexts.contains(&key(&site.str)) {
        return true;
    }
    let mut found = false;
    visit_expr_node(root, |n, _, entering| {
        if !entering || found {
            return;
        }
        match n {
            // secrets.X, secrets['X'] and a bare secrets (toJSON(secrets)) all reach the context
            ExprNode::Variable { name, .. } => found = go_equal_fold(name, "secrets"),
            ExprNode::ObjectDeref { .. } | ExprNode::IndexAccess { .. } => {
                if let Some(p) = deref_path(n) {
                    found = p.join(".") == "github.token";
                }
            }
            _ => {}
        }
    });
    found
}

/// `identity`: the property name and the kind of the operand if it holds a name.
fn identity(n: &ExprNode) -> Option<(String, NameKind)> {
    let name = deref_path(n)?.join(".");
    let k = identity_context(&name)?;
    Some((name, k))
}

/// `exactTargets`: the properties which are compared with a whole name in a condition which must be true as a whole:
/// the operands of && chains. A partial match next to such a comparison cannot widen who passes.
fn exact_targets(root: &ExprNode) -> HashSet<String> {
    fn walk(n: &ExprNode, exact: &mut HashSet<String>) {
        match n {
            ExprNode::LogicalOp { kind: LogicalOpKind::And, left, right } => {
                walk(left, exact);
                walk(right, exact);
            }
            ExprNode::CompareOp { kind: CompareOpKind::Eq, left, right } => {
                for (a, b) in [(left, right), (right, left)] {
                    if let Some((name, _)) = identity(a)
                        && matches!(b.as_ref(), ExprNode::String { .. })
                    {
                        exact.insert(name);
                    }
                }
            }
            // contains(fromJSON('["a", "b"]'), github.actor) tests a list of whole names
            ExprNode::FuncCall { callee, args, .. } if go_equal_fold(callee, "contains") && args.len() == 2 => {
                if let Some((name, _)) = identity(&args[1])
                    && let ExprNode::FuncCall { callee: fj, args: fa, .. } = &args[0]
                    && go_equal_fold(fj, "fromJSON")
                    && fa.len() == 1
                    && matches!(fa[0], ExprNode::String { .. })
                {
                    exact.insert(name);
                }
            }
            _ => {}
        }
    }
    let mut exact = HashSet::new();
    walk(root, &mut exact);
    exact
}

/// `partialMatch`: whether the test `func` of a literal against a name of the kind accepts more than one name that
/// the author means, with the description of the extra names and advice.
fn partial_match(func: &str, kind: NameKind, lit: &str) -> Option<(String, String)> {
    let compare = "compare the whole name with == or, for several names, test a list with contains(fromJSON('[\"a\", \"b\"]'), value)".to_string();
    match kind {
        NameKind::Owner => {
            if lit.ends_with("[bot]") && func != "contains" {
                // Only GitHub appends "[bot]", so a name ending with it is a whole name, or all apps
                return None;
            }
            Some(match func {
                "startswith" => (
                    format!(
                        "an account whose name only begins with {}, such as {}",
                        quote(lit),
                        quote(&format!("{lit}-evil"))
                    ),
                    compare,
                ),
                "endswith" => (
                    format!(
                        "an account whose name only ends with {}, such as {}",
                        quote(lit),
                        quote(&format!("evil-{lit}"))
                    ),
                    compare,
                ),
                _ => (format!("an account whose name only contains {}", quote(lit)), compare),
            })
        }
        NameKind::Repo => Some(match func {
            "startswith" => {
                if lit.contains('/') {
                    return None; // the owner is complete, so only the owner can create a repository
                }
                (
                    format!(
                        "a repository of an owner whose name only begins with {}, such as {}",
                        quote(lit),
                        quote(&format!("{lit}-evil/x"))
                    ),
                    format!(
                        "end the prefix with a slash to match the owner, as in {}, or {compare}",
                        quote(&format!("{lit}/"))
                    ),
                )
            }
            "endswith" => (
                format!(
                    "a fork of the repository by any owner, such as {}",
                    quote(&format!("evil/{}", lit.strip_prefix('/').unwrap_or(lit)))
                ),
                compare,
            ),
            _ => (format!("a repository whose name only contains {}", quote(lit)), compare),
        }),
        NameKind::Ref => {
            if func == "startswith" && lit.ends_with('/') {
                return None; // a namespace like release/ is meant to match every name in it
            }
            let mut fix = "compare the whole name".to_string();
            if func == "startswith" {
                fix += ", or end the prefix with a slash if it is a namespace";
            }
            let verb = match func {
                "startswith" => "begins with",
                "endswith" => "ends with",
                _ => "contains",
            };
            Some((format!("a branch or a tag whose name only {verb} {}", quote(lit)), fix))
        }
    }
}

impl RuleUnsoundPrefixMatch {
    /// `NewRuleUnsoundPrefixMatch`: `refs` makes the rule check the names of branches and tags too.
    pub fn new(refs: bool, bot_condition_on: bool) -> RuleUnsoundPrefixMatch {
        RuleUnsoundPrefixMatch {
            base: RuleBase::new(
                "unsound-prefix-match",
                "Checks expressions which identify an account or a repository by a prefix, a suffix or a part of its name",
            ),
            refs,
            bot_condition_on,
            bot_reports: false,
        }
    }

    fn check_expr(base: &mut RuleBase, refs: bool, bot_reports: bool, o: &ExprOccurrence<'_>, cond: bool) {
        let exact = exact_targets(&o.root);
        let mut negations = 0usize;
        visit_expr_node(&o.root, |node, _, entering| {
            if let ExprNode::NotOp { .. } = node {
                if entering {
                    negations += 1;
                } else {
                    negations -= 1;
                }
                return;
            }
            // A negated match only excludes some names: !startsWith(github.actor, 'bot') does not let the wrong
            // accounts in
            let ExprNode::FuncCall { callee, args, .. } = node else { return };
            if !entering || args.len() != 2 || negations % 2 == 1 {
                return;
            }
            let func = go_to_lower(callee);
            if func != "startswith" && func != "endswith" && func != "contains" {
                return;
            }
            let Some((name, kind)) = identity(&args[0]) else { return };
            let ExprNode::String { value: lit, .. } = &args[1] else { return };
            if lit.is_empty() || exact.contains(&name) {
                return;
            }
            if kind == NameKind::Ref && !refs {
                return;
            }
            if cond
                && bot_reports
                && kind == NameKind::Owner
                && !bot_literal(&args[1]).is_empty()
                && spoofable_actor(&name).is_some()
            {
                return; // bot-conditions reports the comparison with a bot
            }
            let Some((why, advice)) = partial_match(&func, kind, lit) else { return };
            let fn_name = match func.as_str() {
                "startswith" => "startsWith",
                "endswith" => "endsWith",
                _ => "contains",
            };
            base.report_id(
                "unsound-prefix-match",
                o.pos_of(node),
                format!(
                    "{fn_name}({name}, {}) is also true for {why}, which anybody can create. {advice}",
                    go_quote(lit)
                ),
            );
        });
    }
}

impl Pass for RuleUnsoundPrefixMatch {
    fn visit_workflow_pre(&mut self, n: &Workflow) -> VisitResult {
        // bot-conditions is silent on workflows only started by push-like events, so the prefix test stays here
        self.bot_reports = self.bot_condition_on && !bot_conditions_silent(n);
        let sensitive = sensitive_contexts(n);
        let (base, refs, bot_reports) = (&mut self.base, self.refs, self.bot_reports);
        workflow_expr_sites(n, &mut |site| {
            scan_expressions(&site.str, site.cond, &mut |o| {
                // Outside a condition, the result of a name test is a trust decision only when it selects a
                // credential or a runner: GOOS: ${{ contains(github.repository, 'windows') && 'windows' || '' }}
                // is not
                if site.cond || sensitive_context(&sensitive, &site, &o.root) {
                    Self::check_expr(base, refs, bot_reports, o, site.cond);
                }
            });
        });
        Ok(())
    }
}

impl Rule for RuleUnsoundPrefixMatch {
    fn base(&self) -> &RuleBase {
        &self.base
    }
    fn base_mut(&mut self) -> &mut RuleBase {
        &mut self.base
    }
}

/// The factory of the rule, which `rule::PORTED` lists.
pub static FACTORY: RuleFactory = RuleFactory {
    name: "unsound-prefix-match",
    ids: &["unsound-prefix-match"],
    action: ActionScope::Applies,
    action_except: &[],
    new: |env| {
        let cfg = env.config.as_deref();
        if !config_rule_enabled(cfg, "unsound-prefix-match") {
            return Vec::new();
        }
        let refs = config_or_default(cfg).rule_option_bool("unsound-prefix-match", "refs").unwrap_or(false);
        vec![Box::new(RuleUnsoundPrefixMatch::new(refs, config_rule_enabled(cfg, "bot-conditions")))]
    },
};

#[cfg(test)]
mod tests {
    use super::*;
    use crate::rules::bot_conditions;
    use crate::rules::triggers_test::{config, lines, lint, rule_config, with_id};
    use jactionlint_config::Config;
    use jactionlint_core::Error;

    const ID: &str = "unsound-prefix-match";

    fn prefix_src(cond: &str) -> String {
        format!(
            "on: push\njobs:\n  a:\n    runs-on: ubuntu-latest\n    steps:\n      - run: echo\n        if: {cond}\n"
        )
    }

    fn run(cfg: Config, src: &str) -> Vec<Error> {
        lint(&[&FACTORY, &bot_conditions::FACTORY], Some(cfg), src)
    }

    #[test]
    fn unsound_prefix_match() {
        for (cond, want) in [
            // Reported
            ("startsWith(github.actor, 'jdx')", 1),
            ("${{ startsWith(github.actor, 'jdx') }}", 1),
            ("STARTSWITH(github.actor, 'jdx')", 1),
            ("startsWith(github.triggering_actor, 'jdx')", 1),
            ("startsWith(github.event.sender.login, 'jdx')", 1),
            ("startsWith(github.repository_owner, 'jdx')", 1),
            ("startsWith(github.event.pull_request.user.login, 'jdx')", 1),
            ("endsWith(github.actor, 'jdx')", 1),
            ("contains(github.actor, 'jdx')", 1),
            ("startsWith(github.repository, 'jdx')", 1),
            ("endsWith(github.repository, '/mise')", 1),
            ("endsWith(github.repository, 'jdx/mise')", 1),
            ("contains(github.repository, 'jdx')", 1),
            ("startsWith(github.event.pull_request.head.repo.full_name, 'jdx')", 1),
            ("github.event_name == 'push' && startsWith(github.actor, 'a')", 1),
            ("startsWith(github.actor, 'a') || startsWith(github.actor, 'b')", 2),
            ("github.actor == 'jdx' || startsWith(github.actor, 'jdx-')", 1),
            ("startsWith(github.actor, 'jdx') && github.actor != 'x'", 1),
            ("startsWith(github.actor, 'dependabot')", 1),
            // Sound
            ("github.actor == 'jdx'", 0),
            ("startsWith(github.repository, 'jdx/')", 0),
            ("startsWith(github.repository, 'jdx/mise')", 0),
            ("startsWith(github.actor, 'dependabot[bot]')", 0),
            ("endsWith(github.actor, '[bot]')", 0),
            ("!startsWith(github.actor, 'jdx')", 0),
            ("!(startsWith(github.actor, 'jdx') || startsWith(github.actor, 'x'))", 0),
            ("!(!startsWith(github.actor, 'jdx'))", 1),
            ("startsWith(github.actor, '')", 0),
            ("startsWith(github.actor, inputs.user)", 0),
            ("startsWith(inputs.user, 'jdx')", 0),
            ("startsWith(github.event.head_commit.message, 'jdx')", 0),
            ("contains(github.event.head_commit.message, 'jdx')", 0),
            ("contains('jdx jdy', github.actor)", 0),
            ("contains(fromJSON('[\"jdx\", \"jdy\"]'), github.actor)", 0),
            ("startsWith(github.ref, 'refs/tags/v')", 0),
            ("startsWith(github.head_ref, 'renovate')", 0),
            // An exact comparison of the same value in the same && chain decides who passes
            ("github.actor == 'jdx' && startsWith(github.actor, 'j')", 0),
            ("startsWith(github.actor, 'j') && github.actor == 'jdx'", 0),
            ("'jdx' == github.actor && (startsWith(github.actor, 'j') || github.event_name == 'push')", 0),
            ("contains(fromJSON('[\"jdx\"]'), github.actor) && startsWith(github.actor, 'j')", 0),
            ("github.actor == 'jdx' && github.event_name == 'push' && startsWith(github.actor, 'j')", 0),
            ("github.actor != 'jdx' && startsWith(github.actor, 'j')", 1),
            ("github.repository_owner == 'jdx' && startsWith(github.actor, 'j')", 1),
            ("github.actor == github.repository_owner && startsWith(github.actor, 'j')", 1),
        ] {
            let mut c = cond.to_string();
            if c.starts_with('!') {
                c = format!("${{{{ {c} }}}}"); // "!" starts a YAML tag
            }
            let src = if c.contains('"') { prefix_src(&format!("|\n          {c}")) } else { prefix_src(&c) };
            let errs = with_id(run(rule_config(&[ID]), &src), ID);
            assert_eq!(errs.len(), want, "{cond}: {errs:?}");
            assert!(errs.iter().all(|e| e.fix.is_none()));
        }
    }

    #[test]
    fn positions_and_messages() {
        let src = "on: push\njobs:\n  a:\n    runs-on: ubuntu-latest\n    if: |\n      github.event_name == 'push' &&\n      startsWith(github.actor, 'jdx')\n    steps:\n      - if: ${{ endsWith(github.repository, '/mise') }}\n        run: echo\n      - if: ${{ contains(github.repository_owner, 'jdx') }}\n        run: echo\n";
        let errs = with_id(run(rule_config(&[ID]), src), ID);
        assert_eq!(errs.len(), 3, "{errs:?}");
        assert_eq!((errs[0].line, errs[0].column), (7, 7));
        for (e, want) in errs.iter().zip([r#""jdx-evil""#, r#""evil/mise""#, r#"only contains "jdx""#]) {
            assert!(e.message.contains(want), "{want} in {}", e.message);
        }
    }

    #[test]
    fn bot_conditions() {
        let both = || rule_config(&[ID, "bot-conditions"]);
        let src =
            prefix_src("startsWith(github.actor, 'dependabot')").replacen("on: push", "on: [push, pull_request]", 1);
        assert!(lines(&run(both(), &src), ID).is_empty());
        assert_eq!(lines(&run(both(), &src), "bot-conditions").len(), 1);
        // On push alone bot-conditions is silent, so the prefix test is reported here
        let push = prefix_src("startsWith(github.actor, 'dependabot')");
        assert_eq!(lines(&run(both(), &push), ID).len(), 1);
        assert!(lines(&run(both(), &push), "bot-conditions").is_empty());
        // Other names are still reported
        assert_eq!(lines(&run(both(), &prefix_src("startsWith(github.actor, 'jdx')")), ID).len(), 1);
    }

    #[test]
    fn refs_option() {
        for (cond, want) in [
            ("startsWith(github.ref, 'refs/tags/v')", 1),
            ("startsWith(github.ref, 'refs/heads/release/')", 0),
            ("contains(github.head_ref, 'dependabot/')", 1),
            ("endsWith(github.head_ref, '/dependabot/')", 1),
            ("startsWith(github.head_ref, 'renovate')", 1),
            ("endsWith(github.ref_name, '-rc')", 1),
            ("github.ref == 'refs/heads/main' && startsWith(github.ref, 'refs/heads/m')", 0),
        ] {
            let cfg = config("rules:\n  unsound-prefix-match:\n    level: error\n    refs: true\n");
            assert_eq!(lines(&run(cfg, &prefix_src(cond)), ID).len(), want, "{cond}");
        }
    }

    #[test]
    fn sites() {
        let src = "on: push\njobs:\n  a:\n    runs-on: ${{ startsWith(github.repository, 'jdx') && 'self-hosted' || 'ubuntu-latest' }}\n    env:\n      GOOS: ${{ contains(github.repository, 'windows_exporter') && 'windows' || '' }}\n      TRUSTED: ${{ startsWith(github.actor, 'jdx') }}\n    steps:\n      - uses: actions/checkout@v4\n        with:\n          token: ${{ startsWith(github.actor, 'jdx') && secrets.TOKEN }}\n      - run: echo\n        env:\n          T: ${{ endsWith(github.repository, '/x') && github.token || '' }}\n";
        assert_eq!(lines(&run(rule_config(&[ID]), src), ID), [4, 11, 14]);
        // On by default
        let errs = lint(&[&FACTORY], None, &prefix_src("startsWith(github.actor, 'jdx')"));
        assert_eq!(lines(&errs, ID).len(), 1);
    }

    #[test]
    fn self_hosted_literal() {
        let env = "on: push\njobs:\n  a:\n    runs-on: ubuntu-latest\n    env:\n      BUILD: ${{ startsWith(matrix.os, 'self-hosted-') && 'fast' || 'slow' }}\n      B2: ${{ contains(github.repository, 'self-hosted') }}\n    steps:\n      - run: echo\n";
        assert!(lines(&run(rule_config(&[ID]), env), ID).is_empty());
        let runs_on = "on: push\njobs:\n  a:\n    runs-on: ${{ startsWith(github.repository, 'jdx') && matrix.os || 'ubuntu-latest' }}\n    steps:\n      - run: echo\n";
        assert_eq!(lines(&run(rule_config(&[ID]), runs_on), ID), [4]);
    }

    #[test]
    fn sensitive_contexts() {
        let e = "${{ startsWith(github.actor, 'x') && 'a' || 'b' }}";
        let steps = "    steps:\n      - run: echo\n";
        let runs_on = "    runs-on: ubuntu-latest\n";
        let head = "on: push\n";
        for (what, src) in [
            ("runs-on", format!("{head}jobs:\n  a:\n    runs-on: {e}\n{steps}")),
            ("runs-on group", format!("{head}jobs:\n  a:\n    runs-on:\n      group: {e}\n{steps}")),
            ("runs-on labels", format!("{head}jobs:\n  a:\n    runs-on:\n      - {e}\n{steps}")),
            ("environment name", format!("{head}jobs:\n  a:\n{runs_on}    environment: {e}\n{steps}")),
            ("environment name key", format!("{head}jobs:\n  a:\n{runs_on}    environment:\n      name: {e}\n{steps}")),
            (
                "environment url",
                format!("{head}jobs:\n  a:\n{runs_on}    environment:\n      name: x\n      url: {e}\n{steps}"),
            ),
            ("container image", format!("{head}jobs:\n  a:\n{runs_on}    container:\n      image: {e}\n{steps}")),
            (
                "container username",
                format!(
                    "{head}jobs:\n  a:\n{runs_on}    container:\n      image: a:1\n      credentials:\n        username: {e}\n        password: p\n{steps}"
                ),
            ),
            (
                "container password",
                format!(
                    "{head}jobs:\n  a:\n{runs_on}    container:\n      image: a:1\n      credentials:\n        username: u\n        password: {e}\n{steps}"
                ),
            ),
            (
                "service image",
                format!("{head}jobs:\n  a:\n{runs_on}    services:\n      db:\n        image: {e}\n{steps}"),
            ),
            (
                "service password",
                format!(
                    "{head}jobs:\n  a:\n{runs_on}    services:\n      db:\n        image: a:1\n        credentials:\n          username: u\n          password: {e}\n{steps}"
                ),
            ),
            ("workflow permissions", format!("on: push\npermissions: {e}\njobs:\n  a:\n{runs_on}{steps}")),
            (
                "workflow permission scope",
                format!("on: push\npermissions:\n  contents: {e}\njobs:\n  a:\n{runs_on}{steps}"),
            ),
            ("job permissions", format!("{head}jobs:\n  a:\n{runs_on}    permissions: {e}\n{steps}")),
            (
                "job permission scope",
                format!("{head}jobs:\n  a:\n{runs_on}    permissions:\n      contents: {e}\n{steps}"),
            ),
            (
                "workflow call secret",
                format!(
                    "{head}jobs:\n  a:\n    uses: o/r/.github/workflows/x.yml@v1\n    secrets:\n      token: {e}\n"
                ),
            ),
            (
                "secret in env",
                format!(
                    "{head}jobs:\n  a:\n{runs_on}    env:\n      X: ${{{{ startsWith(github.actor, 'x') && secrets.A || 'b' }}}}\n{steps}"
                ),
            ),
            (
                "secret in with",
                format!(
                    "{head}jobs:\n  a:\n{runs_on}    steps:\n      - uses: actions/checkout@v4\n        with:\n          token: ${{{{ startsWith(github.actor, 'x') && secrets.A || 'b' }}}}\n"
                ),
            ),
        ] {
            assert_eq!(lines(&run(rule_config(&[ID]), &src), ID).len(), 1, "{what}");
        }
        for field in [
            format!("    name: {e}\n"),
            format!("    env:\n      X: {e}\n"),
            "    timeout-minutes: ${{ startsWith(github.actor, 'x') && 5 || 6 }}\n".to_string(),
        ] {
            let src = format!("{head}jobs:\n  a:\n{runs_on}{field}{steps}");
            assert!(lines(&run(rule_config(&[ID]), &src), ID).is_empty(), "{field}");
        }
    }

    #[test]
    fn selects_credentials_by_index() {
        for v in ["secrets['TOKEN']", "github['token']", "toJSON(secrets)", "secrets[inputs.name]"] {
            let src = format!(
                "on: push\njobs:\n  a:\n    runs-on: ubuntu-latest\n    steps:\n      - run: echo\n        env:\n          T: ${{{{ startsWith(github.actor, 'jdx') && {v} }}}}\n"
            );
            assert_eq!(lines(&run(rule_config(&[ID]), &src), ID), [8], "{v}");
        }
    }
}
