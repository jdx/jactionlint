//! The port of rule_dependabot_missing_actions_update.go and rule_dependabot_local_actions.go: a repository which has
//! workflows and uses Dependabot also keeps its actions up to date with Dependabot, and the github-actions updates
//! cover the local composite actions which use actions.
//!
//! An update with the "github-actions" ecosystem reads the workflows of ".github/workflows" and the action.yml of the
//! directory it is given, so with "directory: /" the local composite actions of ".github/actions/*" are never updated
//! (zizmor#1806, dependabot-core#6345). A directory of "directories" can be a glob, which is how one entry reaches
//! all of them: "/.github/actions/**/*".
//!
//! The unsafe fix replaces "directory: /" of the only github-actions update by the directories (`localActionsFix`,
//! with the [`DependabotSource`] of dependabot_fix.go).

use std::collections::HashSet;

use jactionlint_config::gopath;
use jactionlint_core::gofmt::go_quote;
use jactionlint_core::{Fix, NoFix, NoFixCode, TextEdit};
use jactionlint_dependabot::{Dependabot, DependabotUpdate};
use jactionlint_workflow::ast::{Exec, Str, Workflow};
use jactionlint_workflow::graph::CallGraph;
use jactionlint_workflow::uses::{UsesKind, UsesRef};
use regex::Regex;

use crate::dependabot::source::{DependabotSource, scalar_token};
use crate::dependabot::{DependabotPass, DependabotRule, DependabotRuleFactory};
use crate::pass::VisitResult;
use crate::rule::RuleBase;
use crate::rules::dependabot_cooldown::updates_disabled;
use crate::support::helpers::rule_enabled;
use crate::support::posture::flatten_steps;

/// The rule ID.
pub const ID: &str = "dependabot-missing-actions-update";

/// `renovateConfigFiles`: the files Renovate reads its configuration from, relative to the root of the repository.
const RENOVATE_CONFIG_FILES: &[&str] = &[
    "renovate.json",
    "renovate.json5",
    ".renovaterc",
    ".renovaterc.json",
    ".renovaterc.json5",
    ".github/renovate.json",
    ".github/renovate.json5",
    ".gitlab/renovate.json",
    ".gitlab/renovate.json5",
];

/// `RuleDependabotMissingActionsUpdate`.
pub struct RuleDependabotMissingActionsUpdate {
    base: RuleBase,
    /// The root of the repository which has the configuration.
    root: String,
    /// The files of the local actions of the repository (`Project.ActionFiles`).
    action_files: Vec<String>,
    /// The content of the file for the fix of the second check. `None` when it is not known.
    src: Option<DependabotSource>,
}

impl RuleDependabotMissingActionsUpdate {
    /// `NewRuleDependabotMissingActionsUpdate`. `action_files` are the paths of the action metadata files of the
    /// repository, as the call graph finds them.
    pub fn new(root: &str, action_files: Vec<String>) -> RuleDependabotMissingActionsUpdate {
        RuleDependabotMissingActionsUpdate {
            base: RuleBase::new(
                ID,
                "Checks that dependabot.yml updates github-actions when the repository has workflows",
            ),
            root: root.to_string(),
            action_files,
            src: None,
        }
    }

    fn workflows_dir(&self) -> String {
        gopath::join(&[&self.root, ".github", "workflows"])
    }

    /// `whereActionsAreUsed`: where the repository uses actions that Dependabot can update, for the message ("in its
    /// workflows", or with the local composite actions), and, when local actions use them, the entries of
    /// "directories" that cover the root and those actions. `None` when none does. For the message of a disabled
    /// update the advice is the suffix ` with "directories: [...]"`, for a missing update (`entries_only`) the entries
    /// alone.
    fn where_actions_are_used(&self, updates: &[&DependabotUpdate], entries_only: bool) -> Option<(String, String)> {
        let in_workflows = has_external_actions(&self.workflows_dir());
        let locals = local_actions_with_external_uses(&self.root, &self.action_files);
        let where_ = match (in_workflows, locals.is_empty()) {
            (true, true) => "in its workflows".to_string(),
            (true, false) => {
                format!("in its workflows and in the local composite actions in {}", show_directories(&locals))
            }
            (false, false) => format!("in the local composite actions in {}", show_directories(&locals)),
            (false, true) => return None,
        };
        let mut advice = String::new();
        if !locals.is_empty() {
            advice = suggest_directories(updates, &locals, true).join(", ");
            if !entries_only {
                advice = format!(" with \"directories: [{advice}]\"");
            }
        }
        Some((where_, advice))
    }

    /// `checkLocalActions`: reports the local composite actions that the github-actions updates of the file do not
    /// cover.
    fn check_local_actions(&mut self, updates: &[&DependabotUpdate]) {
        let dirs = local_actions_with_external_uses(&self.root, &self.action_files);
        let mut missing = Vec::new();
        for dir in dirs {
            let mut covered = false;
            for u in updates {
                if u.directory.as_ref().is_some_and(|d| directory_covers(&d.value, &dir, false)) {
                    covered = true;
                }
                if u.directories().iter().any(|d| directory_covers(&d.value, &dir, true)) {
                    covered = true;
                }
            }
            if !covered {
                missing.push(dir);
            }
        }
        if missing.is_empty() {
            return;
        }
        let first = updates[0];
        let pos = match (&first.directory, first.directories().first()) {
            (Some(d), _) => d.pos,
            (None, Some(d)) => d.pos,
            (None, None) => first.pos,
        };
        let shown = show_directories(&missing);
        let suggest = suggest_directories(updates, &missing, false);
        let msg = format!(
            "the \"github-actions\" update does not cover the local composite actions in {shown}, which use actions, so Dependabot never updates them: it reads the workflows and the \"action.yml\" of the directories it is given, and the directory \"/\" is the workflows and the root only. add them: \"directories: [{}]\"",
            suggest.join(", ")
        );
        match self.local_actions_fix(updates, &suggest) {
            Ok(fix) => self.base.report_with_fix(ID, pos, msg, Some(fix)),
            Err(why) => {
                self.base.report_id(ID, pos, msg);
                self.base.no_fix_last(why);
            }
        }
    }

    /// `localActionsFix`: replaces "directory: /" of the only github-actions update by the list of directories, when
    /// the key is written as a plain block mapping entry the edit can read.
    fn local_actions_fix(&self, updates: &[&DependabotUpdate], suggest: &[String]) -> Result<Fix, NoFix> {
        let unsupported = || {
            NoFix {
            code: NoFixCode::UnsupportedShape,
            reason: "the update is not a single \"directory: /\" written in a way the fix can edit, add the directories by hand".to_string(),
            option: String::new(),
        }
        };
        let Some(src) = &self.src else { return Err(unsupported()) };
        if updates.len() != 1 {
            return Err(unsupported());
        }
        let u = updates[0];
        let Some(dir) = &u.directory else { return Err(unsupported()) };
        if normalize_directory(&dir.value) != "/" || !u.directories().is_empty() {
            return Err(unsupported());
        }
        let Some(k) = src.key_of_value_at(dir.pos, "directory") else { return Err(unsupported()) };
        let quoted = matches!(k.rest.first(), Some(b'"' | b'\''));
        let Some(n) = scalar_token(k.rest, &dir.value, quoted) else { return Err(unsupported()) };
        let Some(l) = src.line(dir.pos.line) else { return Err(unsupported()) };
        let value_start = l.start + dir.pos.col - 1;
        let key_start = l.start + k.indent;
        if key_start > value_start || value_start > l.start + l.content.len() {
            return Err(unsupported());
        }
        Ok(Fix {
            description: "Update the local composite actions too".to_string(),
            // It makes Dependabot propose updates it did not, so it is not applied without being asked
            unsafe_: true,
            edits: vec![TextEdit {
                start: key_start,
                end: value_start + n,
                new_text: format!("directories: [{}]", suggest.join(", ")),
            }],
        })
    }
}

/// `usesRenovate`: whether the repository is configured for Renovate, which updates the actions instead.
pub fn uses_renovate(root: &str) -> bool {
    for f in RENOVATE_CONFIG_FILES {
        if std::fs::metadata(gopath::join(&[root, f])).is_ok_and(|m| !m.is_dir()) {
            return true;
        }
    }
    // Renovate also reads the "renovate" key of package.json
    if let Ok(b) = std::fs::read(gopath::join(&[root, "package.json"])) {
        let s = String::from_utf8_lossy(&b);
        if let Ok(serde_json::Value::Object(pkg)) = serde_json::from_str::<serde_json::Value>(&s) {
            return pkg.contains_key("renovate");
        }
    }
    false
}

/// Parses the file, `None` when it cannot be read or is not YAML.
fn parse_file(path: &str, action: bool) -> Option<Workflow> {
    let b = std::fs::read(path).ok()?;
    let src = jactionlint_yaml::decode_first_document(&b).ok()?;
    let (w, _) = if action { jactionlint_workflow::parse_action(&src) } else { jactionlint_workflow::parse(&src) };
    w
}

/// `hasExternalActions`: whether a workflow in the directory uses an action or a reusable workflow which Dependabot
/// can update: not a local path and not a docker:// image. The workflows are parsed, so a `uses:` in the text of a
/// script does not count and a value on the next line does. A file that does not parse is skipped.
pub fn has_external_actions(dir: &str) -> bool {
    let Ok(rd) = std::fs::read_dir(dir) else { return false };
    let mut entries: Vec<(String, bool)> = rd
        .flatten()
        .map(|e| (e.file_name().to_string_lossy().into_owned(), e.file_type().is_ok_and(|t| t.is_dir())))
        .collect();
    entries.sort();
    for (n, is_dir) in entries {
        if is_dir || !(n.ends_with(".yml") || n.ends_with(".yaml")) {
            continue;
        }
        if parse_file(&gopath::join(&[dir, &n]), false).is_some_and(|w| workflow_has_external_actions(&w)) {
            return true;
        }
    }
    false
}

/// `localActionsWithExternalUses`: the directories ("/" and then the path from the root of the repository, with a
/// slash in front) of the local composite actions whose steps use an action or a reusable workflow that Dependabot
/// can update, in order. A file that does not parse is skipped.
pub fn local_actions_with_external_uses(root: &str, action_files: &[String]) -> Vec<String> {
    let mut dirs = Vec::new();
    let mut seen = HashSet::new();
    for f in action_files {
        let Some(rel) = gopath::rel_slash(root, f) else { continue };
        let dir = normalize_directory(&gopath::slash_dir(&rel));
        if seen.contains(&dir) {
            continue;
        }
        if !parse_file(f, true).is_some_and(|w| workflow_has_external_actions(&w)) {
            continue;
        }
        seen.insert(dir.clone());
        dirs.push(dir);
    }
    dirs.sort();
    dirs
}

/// `isUpdatableUses`: whether a `uses:` value is an action or a reusable workflow which Dependabot can update: not a
/// local path, not a docker:// image and not a value that has an expression.
fn is_updatable_uses(uses: Option<&Str>) -> bool {
    let Some(uses) = uses else { return false };
    let u = UsesRef::parse(&uses.value);
    !u.dynamic && matches!(u.kind, UsesKind::Action | UsesKind::ReusableWorkflow)
}

/// `workflowHasExternalActions`: whether a job of the workflow calls a reusable workflow, or a step of it (a step of
/// the synthetic job of a composite action too) uses an action, that Dependabot can update.
pub fn workflow_has_external_actions(w: &Workflow) -> bool {
    for j in w.jobs.iter().flat_map(|m| m.values()) {
        if j.workflow_call.as_ref().is_some_and(|c| is_updatable_uses(c.uses.as_ref())) {
            return true;
        }
        for s in flatten_steps(j.steps.as_deref().unwrap_or_default()) {
            if let Some(Exec::Action(a)) = &s.exec
                && is_updatable_uses(a.uses.as_ref())
            {
                return true;
            }
        }
    }
    false
}

/// `normalizeDependabotDirectory`: a directory of a Dependabot update the way directories of the repository are
/// written here: a slash in front, none at the end ("/" for the root).
pub fn normalize_directory(d: &str) -> String {
    // path.Clean: the directories of Dependabot use `/` on every platform
    gopath::slash_clean(&format!("/{}", d.trim()))
}

/// `dependabotGlob`: a glob of "directories" as a regular expression: "*" matches the characters of one name, "?" one
/// of them, and "**" any number of directories ("a/**/b" matches "a/b" and "a/x/y/b"; "a/**/*" matches every
/// directory below a).
pub fn glob_regex(pattern: &str) -> Option<Regex> {
    let norm = normalize_directory(pattern);
    if norm == "/**/*" {
        // "**/*" is documented as "the current directory and the recursive subdirectories": it covers the root too
        return Regex::new(r"^/.*$").ok();
    }
    let segs: Vec<&str> = norm.split('/').skip(1).collect();
    let mut b = String::from("^");
    for (i, seg) in segs.iter().enumerate() {
        let last = i == segs.len() - 1;
        if *seg == "**" {
            b.push_str(if last { "(?:/.*)?" } else { "(?:/[^/]+)*" });
            continue;
        }
        b.push('/');
        if *seg == "*" {
            b.push_str("[^/]+"); // a name, not nothing
            continue;
        }
        for c in seg.chars() {
            match c {
                '*' => b.push_str("[^/]*"),
                '?' => b.push_str("[^/]"),
                _ => b.push_str(&regex::escape(c.encode_utf8(&mut [0; 4]))),
            }
        }
    }
    if segs.len() == 1 && segs[0].is_empty() {
        b.push('/');
    }
    b.push('$');
    Regex::new(&b).ok()
}

/// `dependabotDirectoryCovers`: whether the directory entry of an update names the directory. Only the entries of
/// "directories" are globs: the documentation of Dependabot says that "directories" supports globbing and the wildcard
/// character, and that "directory" does not.
pub fn directory_covers(entry: &str, dir: &str, glob: bool) -> bool {
    if normalize_directory(entry) == dir {
        return true;
    }
    if !glob || !entry.contains(['*', '?']) {
        return false;
    }
    glob_regex(entry).is_some_and(|re| re.is_match(dir))
}

/// `showDirectories`: the first directories of the local actions for a message, with the number of the others.
fn show_directories(dirs: &[String]) -> String {
    let mut shown = Vec::new();
    for (i, d) in dirs.iter().enumerate() {
        if i == 3 {
            shown.push(format!("and {} more", dirs.len() - 3));
            break;
        }
        shown.push(go_quote(d));
    }
    shown.join(", ")
}

/// `suggestDirectories`: the quoted entries of the "directories" which updates the local actions in missing: what the
/// updates name now stays, then "/" when they name it, a local action is in the root or `with_root` is set (the
/// workflows are read from it), the glob for the actions below .github/actions and the other directories.
pub fn suggest_directories(updates: &[&DependabotUpdate], missing: &[String], with_root: bool) -> Vec<String> {
    let glob = if missing.iter().any(|d| d.starts_with("/.github/actions/")) { "/.github/actions/**/*" } else { "" };
    let mut suggest = Vec::new();
    let mut seen = HashSet::new();
    let mut add = |entry: &str| {
        let key = if entry.contains(['*', '?']) { entry.trim().to_string() } else { normalize_directory(entry) };
        if seen.insert(key) {
            suggest.push(go_quote(entry));
        }
    };
    let mut root_named = with_root || missing.iter().any(|d| d == "/");
    for u in updates {
        if u.directory.as_ref().is_some_and(|d| normalize_directory(&d.value) == "/")
            || u.directories().iter().any(|d| normalize_directory(&d.value) == "/")
        {
            root_named = true;
        }
    }
    if root_named {
        add("/"); // the workflows are read from the root
    }
    for u in updates {
        if let Some(d) = &u.directory {
            add(&d.value);
        }
        for d in u.directories() {
            add(&d.value);
        }
    }
    if !glob.is_empty() {
        add(glob);
    }
    for d in missing {
        if !d.starts_with("/.github/actions/") {
            add(d);
        }
    }
    suggest
}

impl DependabotPass for RuleDependabotMissingActionsUpdate {
    fn visit_dependabot_post(&mut self, d: &Dependabot) -> VisitResult {
        let updates: Vec<&DependabotUpdate> = d
            .updates()
            .iter()
            .filter(|u| u.package_ecosystem.as_ref().is_some_and(|e| e.value == "github-actions"))
            .collect();
        if !updates.is_empty() {
            if uses_renovate(&self.root) {
                return Ok(());
            }
            // An update which is disabled (open-pull-requests-limit: 0, or an ignore of every dependency) opens no
            // pull request: it updates nothing, in its directory or anywhere
            let active: Vec<&DependabotUpdate> = updates.iter().copied().filter(|u| !updates_disabled(u)).collect();
            if !active.is_empty() {
                self.check_local_actions(&active);
                return Ok(());
            }
            if let Some((where_, advice)) = self.where_actions_are_used(&updates, false) {
                let m = format!(
                    "this repository uses actions {where_} but every update with the \"github-actions\" package ecosystem is disabled (\"open-pull-requests-limit: 0\", or an \"ignore\" of every dependency), so Dependabot never updates them. enable one of them{advice}"
                );
                self.base.report_id(ID, updates[0].pos, m);
            }
            return Ok(());
        }
        if uses_renovate(&self.root) {
            return Ok(());
        }
        if let Some((where_, advice)) = self.where_actions_are_used(&[], true) {
            let directories =
                if advice.is_empty() { "\"directory: /\"".to_string() } else { format!("\"directories: [{advice}]\"") };
            let m = format!(
                "this repository uses actions {where_} but no update has the \"github-actions\" package ecosystem, so Dependabot never updates them. add an update with \"package-ecosystem: github-actions\" and {directories}"
            );
            self.base.report_id(ID, d.pos, m);
        }
        Ok(())
    }
}

impl DependabotRule for RuleDependabotMissingActionsUpdate {
    fn base(&self) -> &RuleBase {
        &self.base
    }
    fn base_mut(&mut self) -> &mut RuleBase {
        &mut self.base
    }
}

/// The files of the local actions of the repository, as `Project.ActionFiles` (the action files of the call graph).
fn action_files(graph: Option<&CallGraph>) -> Vec<String> {
    graph.map(CallGraph::action_paths).unwrap_or_default()
}

pub static FACTORY: DependabotRuleFactory = DependabotRuleFactory {
    name: ID,
    ids: &[ID],
    new: |ctx| {
        if !rule_enabled(ctx.config.as_deref(), ID) {
            return None;
        }
        let root = ctx.project_root?;
        let mut r = RuleDependabotMissingActionsUpdate::new(root, action_files(ctx.graph));
        r.src = Some(DependabotSource::new(ctx.src));
        Some(Box::new(r))
    },
};

#[cfg(test)]
mod tests;
