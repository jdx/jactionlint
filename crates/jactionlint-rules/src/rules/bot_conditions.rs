//! The port of rule_bot_conditions.go: conditions which trust a bot by `github.actor`.

use std::sync::LazyLock;

use jactionlint_core::gofmt::{go_equal_fold, go_quote, go_to_lower};
use jactionlint_core::{Fix, NoFix, NoFixCode, TextEdit};
use jactionlint_expr::{CompareOpKind, ExprNode, LogicalOpKind, visit_expr_node};
use jactionlint_workflow::ast::{Event, Job, Step, Str, Workflow};
use regex::Regex;

use crate::pass::{Pass, VisitResult};
use crate::rule::{ActionScope, Rule, RuleBase, RuleFactory};
use crate::support::exprs::{is_expr_ident_char, parse_whole_expr, token_pos};
use crate::support::source::SourceIndex;

/// `RuleBotConditions`: conditions which trust an account by checking who "the actor" is. `github.actor` is the
/// account which caused the last event, not the one who created the pull request or the branch, so a condition like
/// `github.actor == 'dependabot[bot]'` can be satisfied by a change that dependabot never authored.
pub struct RuleBotConditions {
    base: RuleBase,
    src: Option<SourceIndex>,
    /// The only events are pull_request and pull_request_target, which have the PR author.
    pr_only: bool,
    events: BotEvents,
}

/// `spoofableActors`: the properties which hold the last actor, with the property of the pull request author to use
/// instead, or an empty string when there is none.
pub(crate) fn spoofable_actor(name: &str) -> Option<&'static str> {
    Some(match name {
        "github.actor" | "github.triggering_actor" | "github.event.sender.login" => {
            "github.event.pull_request.user.login"
        }
        "github.actor_id" | "github.event.sender.id" => "github.event.pull_request.user.id",
        "github.event.sender.node_id" => "",
        _ => return None,
    })
}

/// `botIDs`: the account IDs of GitHub's well-known bots.
fn bot_id(id: &str) -> Option<&'static str> {
    match id {
        "49699333" => Some("dependabot[bot]"),
        "41898282" => Some("github-actions[bot]"),
        "29139614" => Some("renovate[bot]"),
        _ => None,
    }
}

static BOT_ACCOUNT_RE: LazyLock<Regex> = LazyLock::new(|| Regex::new(r"[A-Za-z0-9_.-]+\[bot\]").unwrap());

const BOT_NAME_PREFIXES: [&str; 4] = ["dependabot", "renovate", "github-actions", "copilot"];

/// `botEvents`: what the known events of the workflow tell about the account which started the run.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum BotEvents {
    /// The events are not known (a reusable workflow or an action nothing in the repository calls), so nothing is
    /// assumed about the payload.
    Unknown,
    /// Every event is pull_request or pull_request_target, which have the author of the pull request.
    PrOnly,
    /// A pull request event can start the run next to others, so the author exists on some runs.
    Mixed,
    /// The events are known and none has a pull request. There is no author to check instead.
    NoPr,
    /// Every event is started by an account with write access (push, a manual run, a release...), so the actor is
    /// the person who made it and there is nothing to spoof.
    PushLike,
}

/// `pushLikeEvents`: the events which only people with write access to the repository start (or the repository
/// itself, for a schedule).
fn push_like_event(name: &str) -> bool {
    matches!(name, "push" | "schedule" | "workflow_dispatch" | "repository_dispatch" | "release" | "create" | "delete")
}

/// `prPayloadEvents`: the events whose payload has github.event.pull_request.
fn pr_payload_event(name: &str) -> bool {
    matches!(name, "pull_request" | "pull_request_target" | "pull_request_review" | "pull_request_review_comment")
}

/// `onlyPullRequestEvents`: every event is pull_request or pull_request_target.
fn only_pull_request_events(events: &[&Event]) -> bool {
    events.iter().all(|e| matches!(go_to_lower(e.event_name()).as_str(), "pull_request" | "pull_request_target"))
}

/// `classifyBotEvents`: sorts the events which can start the run by what the rule can say about the author.
fn classify_bot_events(events: &[&Event]) -> BotEvents {
    let (mut all_pr, mut any_pr, mut push_like) = (true, false, true);
    for e in events {
        let name = go_to_lower(e.event_name());
        if pr_payload_event(&name) {
            any_pr = true;
        } else {
            all_pr = false;
        }
        if !push_like_event(&name) {
            push_like = false;
        }
    }
    if all_pr {
        // Every event has the pull request payload, so the author exists on all of them.
        BotEvents::PrOnly
    } else if any_pr {
        BotEvents::Mixed
    } else if push_like {
        BotEvents::PushLike
    } else {
        BotEvents::NoPr
    }
}

/// `botConditionsSilent`: bot-conditions has nothing to say about the workflow because every event that can start it
/// is started by an account with write access.
pub(crate) fn bot_conditions_silent(w: &Workflow) -> bool {
    let (events, known) = w.actor_events();
    known && classify_bot_events(&events) == BotEvents::PushLike
}

/// `authorOfPullRequest`: the properties which hold the author of the pull request.
fn author_of_pull_request(name: &str) -> bool {
    matches!(name, "github.event.pull_request.user.login" | "github.event.pull_request.user.id")
}

/// `checksBotAuthor`: the condition can only be true when the author of the pull request is a bot: it is a
/// comparison of the author with a bot, or a conjunction with such a comparison among its operands. Then a test of
/// the actor next to it adds nothing an attacker could use (zizmor#1914).
fn checks_bot_author(n: &ExprNode) -> bool {
    match n {
        ExprNode::LogicalOp { kind, left, right } => {
            *kind == LogicalOpKind::And && (checks_bot_author(left) || checks_bot_author(right))
        }
        ExprNode::CompareOp { kind: CompareOpKind::Eq, left, right } => {
            [(left, right), (right, left)].iter().any(|(a, b)| {
                deref_path(a).is_some_and(|p| author_of_pull_request(&p.join("."))) && !bot_literal(b).is_empty()
            })
        }
        _ => false,
    }
}

/// `spoofableOperand`: the operand `a` if it is a property that holds the last actor, with the other operand.
fn spoofable_operand<'n>(a: &'n ExprNode, other: &'n ExprNode) -> Option<(&'n ExprNode, &'n ExprNode)> {
    let path = deref_path(a)?;
    spoofable_actor(&path.join(".")).map(|_| (a, other))
}

/// `derefPath`: the names of a property access such as `github.event.sender.login`, in lower case.
pub(crate) fn deref_path(mut n: &ExprNode) -> Option<Vec<String>> {
    let mut path = Vec::new();
    loop {
        match n {
            ExprNode::ObjectDeref { receiver, property } => {
                path.push(go_to_lower(property));
                n = receiver;
            }
            // github['actor'] reads the same property as github.actor
            ExprNode::IndexAccess { operand, index } => {
                let ExprNode::String { value, .. } = index.as_ref() else { return None };
                path.push(go_to_lower(value));
                n = operand;
            }
            ExprNode::Variable { name, .. } => {
                path.push(go_to_lower(name));
                path.reverse();
                return Some(path);
            }
            _ => return None,
        }
    }
}

/// `botLiteral`: a bot account name or ID the operand holds, or an empty string.
pub(crate) fn bot_literal(n: &ExprNode) -> String {
    match n {
        ExprNode::String { value, .. } => {
            let v = go_to_lower(value);
            if v.contains("[bot]") {
                if let Some(m) = BOT_ACCOUNT_RE.find(value) {
                    return m.as_str().to_string();
                }
                return value.clone();
            }
            if let Some(b) = bot_id(&v) {
                return b.to_string();
            }
            if BOT_NAME_PREFIXES.iter().any(|p| v == *p || v.starts_with(&format!("{p}["))) {
                return value.clone();
            }
        }
        ExprNode::Int { value, .. } => {
            if let Some(b) = bot_id(&value.to_string()) {
                return b.to_string();
            }
        }
        ExprNode::FuncCall { callee, args, .. } if go_equal_fold(callee, "fromJSON") && args.len() == 1 => {
            return bot_literal(&args[0]);
        }
        _ => {}
    }
    String::new()
}

fn preferred_actor(name: &str) -> &'static str {
    if name.ends_with("id") { "github.event.pull_request.user.id" } else { "github.event.pull_request.user.login" }
}

impl RuleBotConditions {
    /// `NewRuleBotConditions`: the source of the file lets the rule attach fixes to its findings.
    pub fn new(src: Option<&[u8]>) -> RuleBotConditions {
        RuleBotConditions {
            base: RuleBase::new("bot-conditions", "Checks for conditions which trust a bot account by github.actor"),
            src: src.map(SourceIndex::new),
            pr_only: false,
            events: BotEvents::Unknown,
        }
    }

    fn check_cond(&mut self, s: Option<&Str>) {
        let Some(s) = s else { return };
        let Some((node, text, base)) = parse_whole_expr(s) else { return };
        if checks_bot_author(&node) {
            return;
        }
        let mut reported = false;
        // negations is the number of "!" operators around the node. An odd number inverts the meaning: the actor
        // test then only decides what the guarded job or step skips, a spoofed bot gains nothing.
        let mut negations = 0usize;
        visit_expr_node(&node, |n, _, entering| {
            if let ExprNode::NotOp { .. } = n {
                if entering {
                    negations += 1;
                } else {
                    negations -= 1;
                }
            }
            if !entering || reported {
                return; // one finding for a condition is enough: the fix is the same for all of them
            }
            let inverted = negations % 2 == 1;
            match n {
                ExprNode::CompareOp { kind, left, right } => {
                    // "x != bot" is an equality when it is negated an odd number of times, and "x == bot" is not
                    // one then
                    if !(*kind == CompareOpKind::Eq && !inverted || *kind == CompareOpKind::NotEq && inverted) {
                        return;
                    }
                    if let Some((r, o)) = spoofable_operand(left, right).or_else(|| spoofable_operand(right, left)) {
                        reported = self.check_bot(s, &text, base, r, o);
                    }
                }
                ExprNode::FuncCall { callee, args, .. } => {
                    if inverted || args.len() != 2 {
                        return; // !contains(github.actor, '[bot]') only skips what the condition guards
                    }
                    let found = match go_to_lower(callee).as_str() {
                        "startswith" | "endswith" => spoofable_operand(&args[0], &args[1]),
                        "contains" => {
                            spoofable_operand(&args[0], &args[1]).or_else(|| spoofable_operand(&args[1], &args[0]))
                        }
                        _ => None,
                    };
                    if let Some((r, o)) = found {
                        reported = self.check_bot(s, &text, base, r, o);
                    }
                }
                _ => {}
            }
        });
    }

    fn check_bot(&mut self, s: &Str, text: &str, base: usize, r: &ExprNode, other: &ExprNode) -> bool {
        let bot = bot_literal(other);
        if bot.is_empty() {
            return false;
        }
        let name = deref_path(r).unwrap_or_default().join(".");
        if self.events == BotEvents::PushLike {
            // The run of a push has no pull request, and the pusher has write access: the issue is about the author
            // of a pull request, which no event of this workflow has.
            return true;
        }
        let tok = r.token();
        let pos = token_pos(self.src.as_ref(), s, base, tok);
        let head = format!(
            "{} holds the account of the last event and not the author of the change, so it can be spoofed and comparing it with the bot {} does not prove that the bot made the change. ",
            go_quote(&name),
            go_quote(&bot)
        );
        let msg = match self.events {
            BotEvents::NoPr => format!(
                "{head}no event of this workflow has a pull request, so there is no author of a pull request to check: check who made the change from the payload of the event"
            ),
            BotEvents::Mixed => format!(
                "{head}on a pull request check the author of the pull request instead, e.g. {}. this field does not exist on the other events of the workflow, where the condition needs another test",
                go_quote(preferred_actor(&name))
            ),
            _ => {
                format!("{head}check the author of the pull request instead, e.g. {}", go_quote(preferred_actor(&name)))
            }
        };
        // The author of the pull request is a different account from the actor when somebody else pushed to the
        // branch. The condition then holds where it did not, so the fix is unsafe.
        match self.fix(s, text, base, tok.offset, &name) {
            Ok(fix) => self.base.report_with_fix("bot-conditions", pos, msg, Some(fix)),
            Err(why) => {
                self.base.report_id("bot-conditions", pos, msg);
                self.base.no_fix_last(why);
            }
        }
        true
    }

    /// The fix of a finding of `checkBot`, or why it has none.
    fn fix(&self, s: &Str, text: &str, base: usize, tok_off: usize, name: &str) -> Result<Fix, NoFix> {
        let repl = spoofable_actor(name).unwrap_or_default();
        if !self.pr_only || repl.is_empty() {
            return Err(NoFix {
                code: NoFixCode::NeedsJudgment,
                reason: "who authored the change is read from another field on other events, or this field has no counterpart on a pull request, so the replacement is a decision. rewrite the condition by hand".into(),
                option: String::new(),
            });
        }
        let shape = || NoFix {
            code: NoFixCode::UnsupportedShape,
            reason: "the access is not written in a way the fix can edit exactly, replace it by hand".into(),
            option: String::new(),
        };
        let Some(src) = &self.src else { return Err(shape()) };
        let Some(off) = src.value_offset(s, base + tok_off) else { return Err(shape()) };
        // Only a plain access written as it is in the table
        let end = tok_off + name.len();
        let Some(written) = text.get(tok_off..end) else { return Err(shape()) };
        if !go_equal_fold(written, name) || !src.matches(off, written) {
            return Err(shape());
        }
        if end < text.len() && is_expr_ident_char(text.as_bytes()[end]) {
            return Err(shape());
        }
        Ok(Fix {
            description: format!("Check {repl} instead of {name}"),
            unsafe_: true,
            edits: vec![TextEdit { start: off, end: off + name.len(), new_text: repl.to_string() }],
        })
    }
}

impl Pass for RuleBotConditions {
    fn visit_workflow_pre(&mut self, n: &Workflow) -> VisitResult {
        // For a reusable workflow and for the metadata of an action the events are those of the workflows which call
        // it; they are unknown when no local workflow calls it. Then the rule judges the condition alone.
        let (events, known) = n.actor_events();
        self.events = BotEvents::Unknown;
        self.pr_only = false;
        if !known {
            return Ok(());
        }
        self.events = classify_bot_events(&events);
        self.pr_only = self.events == BotEvents::PrOnly && only_pull_request_events(&events);
        Ok(())
    }

    fn visit_job_pre(&mut self, n: &Job) -> VisitResult {
        self.check_cond(n.if_.as_ref());
        Ok(())
    }

    fn visit_step(&mut self, n: &Step) -> VisitResult {
        self.check_cond(n.if_.as_ref());
        Ok(())
    }
}

impl Rule for RuleBotConditions {
    fn base(&self) -> &RuleBase {
        &self.base
    }
    fn base_mut(&mut self) -> &mut RuleBase {
        &mut self.base
    }
}

/// The factory of the rule, which `rule::PORTED` lists.
pub static FACTORY: RuleFactory = RuleFactory {
    name: "bot-conditions",
    ids: &["bot-conditions"],
    action: ActionScope::CallerDependent,
    action_except: &[],
    new: |env| vec![Box::new(RuleBotConditions::new(Some(env.src)))],
};

#[cfg(test)]
mod tests {
    use super::*;
    use crate::rules::triggers_test::{apply, config, lint, with_id};

    fn bot_config() -> jactionlint_config::Config {
        config("rules:\n  bot-conditions: warn\n")
    }

    fn errs(src: &str) -> Vec<jactionlint_core::Error> {
        with_id(lint(&[&FACTORY], Some(bot_config()), src), "bot-conditions")
    }

    fn wf(on: &str, cond: &str) -> String {
        format!("on: {on}\njobs:\n  j:\n    runs-on: ubuntu-latest\n    if: {cond}\n    steps:\n      - run: echo\n")
    }

    #[test]
    fn fix() {
        for (name, on, cond, want, fixable) in [
            (
                "bare",
                "pull_request_target",
                "github.actor == 'dependabot[bot]'",
                "github.event.pull_request.user.login == 'dependabot[bot]'",
                true,
            ),
            (
                "wrapped",
                "pull_request",
                "${{ github.actor == 'dependabot[bot]' && github.repository == 'a/b' }}",
                "${{ github.event.pull_request.user.login == 'dependabot[bot]' && github.repository == 'a/b' }}",
                true,
            ),
            (
                "id",
                "pull_request",
                "github.actor_id == 49699333",
                "github.event.pull_request.user.id == 49699333",
                true,
            ),
            (
                "sender",
                "pull_request",
                "${{ 'dependabot[bot]' == github.event.sender.login }}",
                "${{ 'dependabot[bot]' == github.event.pull_request.user.login }}",
                true,
            ),
            (
                "other events have no pull request",
                "[pull_request, push]",
                "github.actor == 'dependabot[bot]'",
                "github.actor == 'dependabot[bot]'",
                false,
            ),
            (
                "no replacement for the node ID",
                "pull_request",
                "github.event.sender.node_id == 'dependabot[bot]'",
                "github.event.sender.node_id == 'dependabot[bot]'",
                false,
            ),
        ] {
            let src = wf(on, cond);
            let e = errs(&src);
            assert_eq!(e.len(), 1, "{name}: {e:?}");
            assert_eq!(e[0].fix.is_some(), fixable, "{name}");
            if let Some(f) = &e[0].fix {
                assert!(f.unsafe_, "{name}");
            }
            assert_eq!(apply(&src, &e), wf(on, want), "{name}");
        }
    }

    #[test]
    fn only_the_first_of_a_condition() {
        let src = wf("pull_request_target", "github.actor == 'dependabot[bot]' || github.actor == 'renovate[bot]'");
        let e = errs(&src);
        assert_eq!(e.len(), 1);
        // v2 fixes the rest on the next round of --fix
        let once = apply(&src, &e);
        let e = errs(&once);
        assert_eq!(
            apply(&once, &e),
            wf(
                "pull_request_target",
                "github.event.pull_request.user.login == 'dependabot[bot]' || github.event.pull_request.user.login == 'renovate[bot]'"
            )
        );
        assert!(errs(&apply(&once, &e)).is_empty());
    }

    #[test]
    fn polarity() {
        for (cond, want) in [
            ("github.actor == 'dependabot[bot]'", 1),
            ("github.actor != 'dependabot[bot]'", 0),
            ("!(github.actor == 'dependabot[bot]')", 0),
            ("!(github.actor != 'dependabot[bot]')", 1),
            ("!(!(github.actor == 'dependabot[bot]'))", 1),
            ("!(github.actor == 'dependabot[bot]' && github.repository == 'a/b')", 0),
            ("!(github.actor == 'dependabot[bot]' || github.event_name == 'push')", 0),
            ("github.event_name == 'push' || github.actor == 'dependabot[bot]'", 1),
            ("!(github.event_name == 'push') && github.actor == 'dependabot[bot]'", 1),
            ("!contains(github.actor, '[bot]')", 0),
            ("!(!contains(github.actor, '[bot]'))", 1),
        ] {
            assert_eq!(errs(&wf("pull_request_target", &format!("${{{{ {cond} }}}}"))).len(), want, "{cond}");
        }
    }

    #[test]
    fn bracket_access() {
        for (cond, want) in [
            ("github['actor'] == 'dependabot[bot]'", 1),
            ("github.event['sender'].login == 'dependabot[bot]'", 1),
            ("github['event']['sender']['login'] == 'renovate[bot]'", 1),
            ("github['Actor'] == 'dependabot[bot]'", 1),
            ("github['actor'] != 'dependabot[bot]'", 0),
            ("github['repository'] == 'dependabot[bot]'", 0),
            ("github[inputs.who] == 'dependabot[bot]'", 0),
        ] {
            assert_eq!(errs(&wf("pull_request_target", &format!("${{{{ {cond} }}}}"))).len(), want, "{cond}");
        }
    }

    #[test]
    fn all_pull_request_payloads() {
        let src = "on: [pull_request, pull_request_review]\njobs:\n  a:\n    if: github.event.sender.id == 49699333\n    runs-on: ubuntu-latest\n    steps:\n      - run: echo\n";
        let e = errs(src);
        assert_eq!(e.len(), 1);
        assert!(!e[0].message.contains("does not exist on the other events"), "{}", e[0].message);
        assert!(e[0].fix.is_none());
    }
}
