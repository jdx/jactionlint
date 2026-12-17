//! The commands of a script that print text that an outsider wrote (script_taint.go). The data flow of github-env
//! starts from the expressions of the workflow and the variables of the environment; here it also starts from the
//! output of
//!
//!   - `gh pr view` and `gh issue view` with `--json` fields that hold free text (title, body, comments, the head
//!     ref, the files and the author of a pull request), and `gh api repos/.../pulls` and `.../issues` with a `--jq`
//!     filter that selects such a property, or without a filter (the JSON holds them all);
//!   - `git log`, `git show`, `git diff`, `git branch --show-current` and the like, once the pull request is checked
//!     out by an earlier step of the job or by the script: the commit messages, the names of the files, the author
//!     and the name of the branch are then what the pull request says. Without such a checkout the history is the
//!     one of the repository, which the rules leave alone.
//!
//! The lists are the models of CodeQL (actions/ql/lib/ext/config/untrusted_gh_command.yml and
//! untrusted_git_command.yml), which also have the kind of each source. A source that is one line (a title, a
//! branch) cannot add a record to $GITHUB_OUTPUT; the others can.

use jactionlint_shell::runscript::{Command, Script};
use jactionlint_workflow::ast::{Exec, Step};

use super::flow::Flow;
use super::{GoRe, go_regex, trim_space};
use crate::support::helpers::untrusted_string;
use crate::support::posture::{flatten_steps, step_action};
use crate::support::run_context::analyze_script;

/// `taintSource`: a command whose output is text of an outsider.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct TaintSource {
    /// The command as messages name it: `gh pr view --json title`.
    pub desc: String,
    /// What the text is, see [`KIND_TEXT`].
    pub kinds: u8,
}

/// What a source prints. A title or a subject is one line of free text, a body, comments, the files of a pull
/// request or a commit message can have many lines, and the name of a branch or of an account is one line that git
/// and GitHub restrict (it cannot hold a line break). CodeQL calls the last kind "branch" and "username" and does not
/// count it as a source for the injection into $GITHUB_ENV.
pub const KIND_TEXT: u8 = 1;
pub const KIND_MULTI: u8 = 2;
pub const KIND_NAME: u8 = 4;
/// The display name (or the email, the bio ...) of a person: one line like a name, which cannot add a variable to
/// the environment, but free text for a program (it can start with a dash), unlike a branch, a label or a login.
pub const KIND_PERSON: u8 = 8;

impl TaintSource {
    fn new(desc: impl Into<String>, kinds: u8) -> TaintSource {
        TaintSource { desc: desc.into(), kinds }
    }

    /// `multiline`: the text can hold a line break.
    pub fn multiline(&self) -> bool {
        self.kinds & KIND_MULTI != 0
    }

    /// `nameOnly`: the text is only one line that git and GitHub restrict: the name of a branch or of an account, or
    /// the display name of a person.
    pub fn name_only(&self) -> bool {
        self.kinds & !KIND_PERSON == KIND_NAME
    }

    /// `refOrLoginOnly`: the text is only the name of a branch or the login of an account, which is no free text for
    /// a program either: the display name of a person is.
    pub fn ref_or_login_only(&self) -> bool {
        self.kinds == KIND_NAME
    }
}

/// `ghTaintedFields`: the fields of `--json` of `gh pr view` and `gh issue view` that hold text of outsiders, and
/// what each is.
fn gh_tainted_field(verb: &str, field: &str) -> u8 {
    match (verb, field) {
        ("pr", "headRefName") => KIND_NAME,
        ("pr" | "issue", "title") => KIND_TEXT,
        ("pr" | "issue", "body" | "comments") => KIND_MULTI,
        ("pr", "files" | "reviews" | "latestReviews" | "commits") => KIND_MULTI,
        ("pr" | "issue", "author") => KIND_NAME | KIND_PERSON,
        _ => 0,
    }
}

/// `jqUserObjects`: the properties of the JSON of GitHub that hold a user: `.login` of one is the login (no free
/// text), its `.name`, `.email`, `.bio`, `.company`, `.location` and `.blog` are free text that the person typed, and
/// the object itself holds both.
const JQ_USER_OBJECTS: &str = "user|author|committer|assignees?|requested_reviewers|reviewers?|sender|actor|owner|creator|merged_by|closed_by|reviewed_by|mergedBy";

/// `ghJQTokens`: the properties that a `--jq` filter of `gh api` or `gh pr view` selects when it reads text of an
/// outsider.
static GH_JQ_TOKENS: GoRe = GoRe::new(|| {
    go_regex(
        r"\.body\b|\bbody\b|messageBody|\.message\b|\.filename\b|\bpath\b|\bcomments\b|\bfiles\b|\breviews\b|\blatestReviews\b|\bcommits\b",
    )
});
static GH_JQ_TITLE: GoRe = GoRe::new(|| go_regex(r"\.title\b|\btitle\b|messageHeadline"));
static GH_JQ_NAME: GoRe =
    GoRe::new(|| go_regex(&format!(r"headRefName|\.head\.ref\b|\.head\b|\.login\b|\b(?:{JQ_USER_OBJECTS})\b")));
/// A field of a user that is no free text: the login, the numbers, the type and the urls.
static RE_JQ_USER_PLAIN: GoRe = GoRe::new(|| {
    go_regex(&format!(
        r"\b(?:{JQ_USER_OBJECTS})\b(?:\[[^\]]*\])?\??\.(?:login|id|node_id|type|site_admin|avatar_url|html_url|url|gravatar_id)\b"
    ))
});
static RE_JQ_USER_WORD: GoRe = GoRe::new(|| go_regex(&format!(r"\b(?:{JQ_USER_OBJECTS})\b")));

/// The path of the API that lists or reads pull requests and issues, also with a query (`pulls?state=open`).
static RE_GH_API_PATH: GoRe = GoRe::new(|| go_regex(r"(^|/)repos/(?:\$\{\{.*?\}\}|\S)+/(pulls|issues)(?:[/?#]|$)"));
/// The part of that path that holds text of many people: `pulls/7/comments`, `issues/comments`, `pulls/7/files`.
static RE_GH_TEXT_PATH: GoRe = GoRe::new(|| {
    go_regex(r"/(?:pulls|issues)/(?:(?:\$\{\{.*?\}\}|[^/\s])+/)?(?:comments|reviews|files|commits)(?:[/?#]|$)")
});
/// A filter that provably prints a number, a state, a date or a count and no text.
static RE_JQ_HARMLESS: GoRe = GoRe::new(|| {
    go_regex(
        r"^\s*\.(?:number|state|id|url|mergeable|isDraft|draft|merged|mergedAt|createdAt|updatedAt|closedAt|additions|deletions|changedFiles|changed_files|headRefOid|locked|stateReason)(?:\s*\|\s*(?:tostring|not))?\s*$|^\s*\.(?:comments|files|reviews|commits|labels)\s*\|\s*length\s*$",
    )
});
/// The ref of a pull request as an argument of git: `pull/7/head`, `+refs/pull/7/merge:pr`; a url of GitHub is not
/// one.
static RE_PULL_REF_TEXT: GoRe =
    GoRe::new(|| go_regex(r"^\+?(?:refs/)?pull/(?:\$\{\{.*?\}\}|[^\s/])+/(?:head|merge)\b"));
const GIT_SOURCE_VERBS: &[&str] = &["log", "show", "diff", "diff-tree", "branch", "rev-parse", "symbolic-ref"];
/// The placeholders of a pretty format that print text of an outsider, by kind.
static RE_GIT_SUBJECT: GoRe = GoRe::new(|| go_regex(r"%(s|ae|aE|ce|cE)\b|oneline"));
static RE_GIT_BODY: GoRe = GoRe::new(|| go_regex(r"%(b|B|N)\b"));
static RE_GIT_NAME: GoRe = GoRe::new(|| go_regex(r"%(an|aN|cn|cN)\b"));

/// `jqFilter`: the static text of the `--jq` or `-q` option of the command, and whether there is one.
fn jq_filter(c: &Command) -> Option<String> {
    let vals = c.flag_values(&["--jq", "-q"]);
    let w = vals.first()?;
    if !w.dynamic() {
        return Some(w.value.clone());
    }
    Some(String::new()) // a filter that is not known: it may select anything
}

/// `ghTaint`.
fn gh_taint(c: &Command) -> Option<TaintSource> {
    match c.verb() {
        "pr" | "issue" => {
            if c.sub(1) != "view" {
                return None;
            }
            let verb = c.verb();
            let (mut kinds, mut unknown) = (0u8, false);
            for f in c.flag_values(&["--json"]) {
                if f.dynamic() {
                    unknown = true; // the fields are not known
                    continue;
                }
                for name in f.value.split(',') {
                    kinds |= gh_tainted_field(verb, trim_space(name));
                }
            }
            if kinds == 0 && !unknown {
                return None;
            }
            let Some(jq) = jq_filter(c) else {
                // without a filter gh prints compact JSON, where a line break of a text is written \n: one line
                if kinds & !(KIND_NAME | KIND_PERSON) != 0 || unknown {
                    kinds = KIND_TEXT;
                }
                return Some(TaintSource::new(gh_desc(c), kinds));
            };
            if jq_harmless(&jq) {
                return None;
            }
            // a filter prints a string as it is, with its line breaks: what the filter reads decides, and a filter
            // that does not name a property (`.`, `.comments`) prints all the fields that --json asked for
            let sel = jq_kinds(&jq);
            if sel != 0 {
                kinds = sel;
            } else if unknown {
                kinds = KIND_MULTI;
            } else if kinds & (KIND_TEXT | KIND_MULTI) != 0 {
                kinds |= KIND_MULTI;
            }
            Some(TaintSource::new(gh_desc(c), kinds))
        }
        "api" => {
            // `repos/$REPO/pulls/$N` is the path whatever the variables hold
            let path = c.positional.get(1).map_or("", |p| p.value.as_str());
            if path.is_empty() || !RE_GH_API_PATH.is_match(path) {
                return None;
            }
            let Some(jq) = jq_filter(c) else {
                return Some(TaintSource::new(gh_desc(c), KIND_TEXT)); // the JSON holds the title, the body ... on one line
            };
            if jq_harmless(&jq) {
                return None;
            }
            let mut sel = jq_kinds(&jq);
            if sel == 0 {
                // a filter that cannot be read prints what the endpoint has
                sel = if RE_GH_TEXT_PATH.is_match(path) { KIND_MULTI } else { KIND_TEXT };
            }
            Some(TaintSource::new(gh_desc(c), sel))
        }
        _ => None,
    }
}

/// `jqHarmless`: a static filter provably prints no text of an outsider: a number, a state, a date, a count. A
/// filter that is not known is not harmless.
fn jq_harmless(filter: &str) -> bool {
    RE_JQ_HARMLESS.is_match(filter)
}

/// `jqKinds`: which kinds of text a jq filter names, 0 when it names none.
pub fn jq_kinds(filter: &str) -> u8 {
    let mut kinds = 0;
    for (re, kind) in [(&GH_JQ_TOKENS, KIND_MULTI), (&GH_JQ_TITLE, KIND_TEXT), (&GH_JQ_NAME, KIND_NAME)] {
        if re.is_match(filter) {
            kinds |= kind;
        }
    }
    // what is left of a user object after the login and the plain fields is the object itself or a field with text
    // of the person: the strictest of the two
    if RE_JQ_USER_WORD.is_match(&RE_JQ_USER_PLAIN.replace_all(filter, "")) {
        kinds |= KIND_NAME | KIND_PERSON;
    }
    if kinds != 0 && filter.contains("[]") {
        kinds |= KIND_MULTI; // a filter that iterates prints one line for each element
    }
    kinds
}

/// `ghDesc`: the command line as the message shows it: `gh pr view --json title`, `gh api repos/$R/pulls/$N --jq
/// .body`.
fn gh_desc(c: &Command) -> String {
    if c.verb() == "api"
        && let Some(p) = c.positional.get(1)
    {
        let mut d = format!("gh api {}", p.value);
        if let Some(jq) = jq_filter(c)
            && !jq.is_empty()
        {
            d.push_str(" --jq ");
            d.push_str(&jq);
        }
        return d;
    }
    let mut parts = vec!["gh".to_string()];
    for w in &c.positional {
        if w.dynamic() {
            break;
        }
        parts.push(w.value.clone());
        if parts.len() == 3 {
            break;
        }
    }
    for f in &c.flags {
        if f.name == "--json"
            && let Some(v) = &f.value
            && !v.dynamic()
        {
            parts.push("--json".to_string());
            parts.push(v.value.clone());
        }
    }
    parts.join(" ")
}

/// `gitGlobalOptionValues`: the options of git before the subcommand that take the next word as their value (the
/// form with an equal sign or attached to the option has no next word).
const GIT_GLOBAL_OPTION_VALUES: &[&str] =
    &["-C", "-c", "--git-dir", "--work-tree", "--namespace", "--super-prefix", "--config-env"];

/// `gitSubcommand`: the subcommand of git: the first word that is not a global option or the value of one. It is ""
/// when there is none or it is not static.
fn git_subcommand(c: &Command) -> &str {
    let mut i = 0;
    while i < c.args.len() {
        let w = &c.args[i];
        if !w.dynamic() && w.value.starts_with('-') && w.value != "-" {
            if GIT_GLOBAL_OPTION_VALUES.contains(&w.value.as_str()) {
                i += 1; // its value
            }
            i += 1;
            continue;
        }
        if w.dynamic() {
            return "";
        }
        return &w.value;
    }
    ""
}

/// `gitSourceVerb`: the subcommand of git that the command runs when it is one of the sources.
fn git_source_verb(c: &Command) -> Option<&str> {
    let v = git_subcommand(c);
    GIT_SOURCE_VERBS.contains(&v).then_some(v)
}

/// `gitTaint`.
fn git_taint(c: &Command, verb: &str) -> Option<TaintSource> {
    match verb {
        "log" | "show" => {
            let line = c.words.iter().map(|w| w.value.as_str()).collect::<Vec<_>>().join(" ");
            let mut kinds = 0;
            if RE_GIT_SUBJECT.is_match(&line) {
                kinds |= KIND_TEXT;
            }
            if RE_GIT_BODY.is_match(&line) {
                kinds |= KIND_MULTI;
            }
            if RE_GIT_NAME.is_match(&line) {
                kinds |= KIND_NAME | KIND_PERSON;
            }
            (kinds != 0).then(|| TaintSource::new(format!("git {verb} --format"), kinds))
        }
        "diff" | "diff-tree" => Some(TaintSource::new(format!("git {verb}"), KIND_MULTI)),
        "branch" => c.has_flag(&["--show-current"]).then(|| TaintSource::new("git branch --show-current", KIND_NAME)),
        "rev-parse" => c.has_flag(&["--abbrev-ref"]).then(|| TaintSource::new("git rev-parse --abbrev-ref", KIND_NAME)),
        "symbolic-ref" => c.has_flag(&["--short"]).then(|| TaintSource::new("git symbolic-ref --short", KIND_NAME)),
        _ => None,
    }
}

/// `scriptChecksOutPR`: a command of the script before the offset checks out a pull request: `gh pr checkout`, or
/// git with the ref of a pull request in a fetch, a checkout and the like. The text of a comment, of an echo or of
/// a url is not a command.
fn script_checks_out_pr(s: &Script, before: usize) -> bool {
    for other in &s.commands {
        if other.loc.offset >= before {
            break;
        }
        if other.tool == "gh" && other.verb() == "pr" && other.sub(1) == "checkout" {
            return true;
        }
        if other.name == "git" {
            for w in &other.words {
                if (!w.dynamic() || w.value.contains("pull/"))
                    && (RE_PULL_REF_TEXT.is_match(&w.value)
                        || RE_PULL_REF_TEXT.is_match(w.value.trim_start_matches('+')))
                {
                    return true;
                }
            }
        }
    }
    false
}

impl Flow<'_> {
    /// `scriptTaint`: the source of text that the command prints when it is one, see the top of the file.
    pub fn script_taint(&mut self, s: &Script, c: &Command) -> Option<TaintSource> {
        match c.name.as_str() {
            "gh" => gh_taint(c),
            "git" => {
                let verb = git_source_verb(c)?;
                if self.pr_head_checked_out(s, c) { git_taint(c, verb) } else { None }
            }
            _ => None,
        }
    }

    /// `prHeadCheckedOut`: the code of a pull request is in the workspace when the command runs: an earlier step of
    /// the job checks out a head that outsiders control, or the script did it before the command (`gh pr checkout`,
    /// a fetch of refs/pull/N/head).
    fn pr_head_checked_out(&mut self, s: &Script, c: &Command) -> bool {
        if script_checks_out_pr(s, c.loc.offset) {
            return true;
        }
        let Some(job) = self.job else { return false };
        // the steps of a group of steps run together: those of the group of the current step are not before it, and
        // the steps of the groups before it are
        for top in job.steps.as_deref().unwrap_or_default() {
            let group = flatten_steps(std::slice::from_ref(top));
            if group.iter().any(|g| std::ptr::eq(*g, self.step)) {
                break;
            }
            for st in group {
                if self.step_checks_out_pr(st) {
                    return true;
                }
            }
        }
        false
    }

    /// `stepChecksOutPR`: the step puts the code of a pull request in the workspace: a checkout of a head that
    /// outsiders control, or a script that does it.
    fn step_checks_out_pr(&mut self, st: &Step) -> bool {
        match &st.exec {
            Some(Exec::Action(e)) => {
                let Some((_, u)) = step_action(st) else { return false };
                if !u.is_repo_action("actions/checkout") {
                    return false;
                }
                // the ref and the repository of the checkout, like untrusted-checkout reads them
                ["ref", "repository"].iter().any(|name| {
                    e.inputs.as_ref().and_then(|i| i.get(*name)).is_some_and(|i| untrusted_string(&i.value).is_some())
                })
            }
            Some(Exec::Run(e)) => {
                let Some(run) = &e.run else { return false };
                *self.checkouts.entry(st as *const Step).or_insert_with(|| {
                    analyze_script(run, "bash").is_ok_and(|es| script_checks_out_pr(&es, run.value.len() + 1))
                })
            }
            _ => false,
        }
    }
}
