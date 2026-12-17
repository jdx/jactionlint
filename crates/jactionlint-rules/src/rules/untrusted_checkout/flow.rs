//! Follows a revision of a pull request through shell variables and script files for untrusted-checkout
//! (untrusted_checkout_flow.go).
//!
//! The invariant. Taint is a fact about one position of one script, in execution order:
//!
//! - A variable at a position is untrusted, clean or unknown. The value at a position is decided by walking the
//!   assignments before it backwards: an unconditional assignment (not in a branch, loop, function, pipeline or
//!   subshell, not `+=`) REPLACES what came before, so a clean value ends the taint, also of a variable the script
//!   inherited; a conditional one may or may not have happened, so it can only ADD taint and the walk goes on. What
//!   the script started with is the fallback. Unknown (command output, `read`, `eval`, arrays, step outputs) is not
//!   reported: this rule only reports what it can show.
//! - What a script starts with is its environment, a map from name to "untrusted (where from)" or "clean". For a step
//!   it is the env of the workflow, the job, then what earlier steps wrote to $GITHUB_ENV (an unconditional write
//!   replaces, a conditional one can only add), then the env of the step. For a script file that a command starts it
//!   is built from the parent at the call: only the exported variables, evaluated at the call, then the assignments
//!   in front of the call applied last, plus the child's own positional parameters.
//! - The working directory follows literal `cd` commands; a script file is looked up from it. A `cd` that is
//!   conditional, dynamic or absolute makes the directory unknown and the script is not followed.
//! - A value written to $GITHUB_ENV (echo, printf, here document) is judged as a whole: untrusted when its text names
//!   the head, `refs/pull/` or an untrusted variable, clean when it is fully resolved and none of those, unknown
//!   otherwise. Only a clean unconditional value replaces what an earlier step wrote; unknown keeps it.
//! - Reaches the working tree: a command that puts a revision in it (`gitCheckoutVerbs`, `gh pr checkout`) and names
//!   an untrusted word, or a `git fetch` of an untrusted word followed by a command that changes the working tree. A
//!   script file that does that counts at the command that starts it.

use std::collections::{HashMap, HashSet};
use std::fs;
use std::sync::{Arc, LazyLock};

use jactionlint_config::gopath;
use jactionlint_shell::runscript::{self, Command, Heredoc, Script, Word};
use jactionlint_workflow::ast::{Env, Str, Workflow};
use regex::Regex;

use super::Preds;
use crate::rules::untrusted::code::{command_runs_code, quote_name};
use crate::support::helpers::untrusted_value;

/// `maxScriptDepth`: how many levels of script files that start script files are followed.
pub const MAX_SCRIPT_DEPTH: usize = 3;

/// `maxScriptSize`: the size of the largest script file that is read to look for a checkout.
const MAX_SCRIPT_SIZE: u64 = 256 * 1024;

/// What says whether an expression names a revision that someone else controls (`revTaint.pred`).
#[derive(Clone, Copy)]
pub enum Pred<'p> {
    /// `untrustedValue`: the head of a pull request.
    Value,
    /// `RuleUntrustedCheckout.untrusted`: what the rule knows about the head of a pull request.
    Untrusted(&'p Preds),
    /// `RuleUntrustedCheckout.numberValue`: the number of the pull request that a comment is on.
    Number(&'p Preds),
}

impl Pred<'_> {
    pub fn eval(&self, text: &str) -> Option<String> {
        match self {
            Pred::Value => untrusted_value(text),
            Pred::Untrusted(p) => p.untrusted(text),
            Pred::Number(p) => p.number_value(text),
        }
    }
}

/// `revTaint`: which shell variables of a script hold a revision of a pull request.
pub struct RevTaint<'s, 'p> {
    pub s: &'s Script,
    pub pred: Pred<'p>,
    /// A `refs/pull/` word names a revision. The taint of the number of the pull request that a comment is on only has
    /// the contexts of that number and no refs.
    refs: bool,
    /// Follows the number of the pull request that a comment is on (or that a caller passes), for gh pr checkout;
    /// `None` when there is none.
    pub num: Option<Box<RevTaint<'s, 'p>>>,
    /// The environment the script starts with: for each name where an untrusted value comes from, "" for a variable
    /// that is exported but clean.
    pub base: HashMap<String, String>,
    /// The assignments and `for` variables of the script by name, in the order of the script: what [`Self::var_at`]
    /// walks, so that a query visits only the history of its variable.
    events: HashMap<&'s str, Vec<(usize, VarEvent)>>,
    /// What [`Self::var_at`] found for a name and the number of its events before the offset, which is all the value
    /// depends on: the queries at all the offsets between two assignments share one entry.
    memo: HashMap<String, HashMap<usize, String>>,
}

/// An event of [`RevTaint::events`]: an assignment or a `for` variable, by its index in the script.
#[derive(Clone, Copy)]
enum VarEvent {
    Assign(usize),
    For(usize),
}

/// The assignments that set a variable of the script (not the ones in front of a command, which only its environment
/// sees, unless the command declares) and the `for` variables, by name, in the order of the script.
fn var_events(s: &Script) -> HashMap<&str, Vec<(usize, VarEvent)>> {
    let mut m: HashMap<&str, Vec<(usize, VarEvent)>> = HashMap::new();
    for (i, a) in s.assignments.iter().enumerate() {
        if a.cmd.is_none_or(|c| s.commands[c].decl) {
            m.entry(a.name.as_str()).or_default().push((a.loc.offset, VarEvent::Assign(i)));
        }
    }
    for (i, fv) in s.for_vars.iter().enumerate() {
        m.entry(fv.name.as_str()).or_default().push((fv.loc.offset, VarEvent::For(i)));
    }
    for evs in m.values_mut() {
        evs.sort_by_key(|e| e.0);
    }
    m
}

impl<'s, 'p> RevTaint<'s, 'p> {
    /// `newRevTaint`.
    pub fn new(s: &'s Script, base: HashMap<String, String>, pred: Pred<'p>) -> RevTaint<'s, 'p> {
        RevTaint { s, pred, refs: true, num: None, base, events: var_events(s), memo: HashMap::new() }
    }

    /// `newNumberTaint`: follows the number of the pull request that a comment is on, which `gh pr checkout` takes as
    /// a revision.
    pub fn number(s: &'s Script, base: HashMap<String, String>, p: &'p Preds) -> RevTaint<'s, 'p> {
        RevTaint { s, pred: Pred::Number(p), refs: false, num: None, base, events: var_events(s), memo: HashMap::new() }
    }

    /// `names`: the variables that hold a revision of a pull request at the offset: each name of the environment or
    /// set before the offset, asked once.
    pub fn names(&mut self, off: usize) -> HashSet<String> {
        let mut cands: Vec<String> = self.base.keys().cloned().collect();
        for (n, evs) in &self.events {
            if evs.first().is_some_and(|e| e.0 < off) && !self.base.contains_key(*n) {
                cands.push((*n).to_string());
            }
        }
        let mut out = HashSet::new();
        for n in cands {
            if !self.var_at(&n, off).is_empty() {
                out.insert(n);
            }
        }
        out
    }

    /// The variables that the words of the command read and that hold a revision of a pull request at the offset:
    /// the part of [`Self::names`] that [`Preds::command_names_untrusted`](super::Preds::command_names_untrusted) asks
    /// about, without asking about every variable of the script at each command.
    pub fn names_of(&mut self, c: &Command, off: usize) -> HashSet<String> {
        let mut out = HashSet::new();
        for w in &c.words {
            for v in &w.vars {
                if !out.contains(v) && !self.var_at(v, off).is_empty() {
                    out.insert(v.clone());
                }
            }
        }
        out
    }

    /// `varAt`: what the variable holds at the offset when it is untrusted ("" when it is not or when that is not
    /// known). See the invariant at the top of the module. The results are remembered by the number of events of the
    /// variable before the offset (see [`Self::memo`]): a chain like `A=$A$A` would otherwise be walked exponentially,
    /// and many commands after many assignments would ask the same question again for each.
    pub fn var_at(&mut self, name: &str, off: usize) -> String {
        let k = self.events.get(name).map_or(0, |evs| evs.partition_point(|e| e.0 < off));
        if k == 0 {
            return self.base.get(name).cloned().unwrap_or_default();
        }
        if let Some(d) = self.memo.get(name).and_then(|m| m.get(&k)) {
            return d.clone();
        }
        let d = self.walk_var(name, k);
        self.memo.entry(name.to_string()).or_default().insert(k, d.clone());
        d
    }

    /// Walks the first `k` events of the variable backwards, see the invariant at the top of the module.
    fn walk_var(&mut self, name: &str, k: usize) -> String {
        let s = self.s;
        for idx in (0..k).rev() {
            let Some(&(eoff, e)) = self.events.get(name).and_then(|evs| evs.get(idx)) else { break };
            match e {
                VarEvent::For(i) => {
                    for w in &s.for_vars[i].items {
                        let d = self.word_at(Some(w), eoff);
                        if !d.is_empty() {
                            return d;
                        }
                    }
                }
                VarEvent::Assign(i) => {
                    let a = &s.assignments[i];
                    if a.array {
                        continue; // the elements are not followed
                    }
                    if let Some(v) = &a.value {
                        let d = self.word_at(Some(v), a.loc.offset);
                        if !d.is_empty() {
                            return d;
                        }
                    }
                    if !a.cond && !a.append && (a.cmd.is_none() || a.value.is_some()) {
                        return String::new(); // replaced by a value that is not untrusted
                    }
                }
            }
        }
        self.base.get(name).cloned().unwrap_or_default()
    }

    /// `wordAt`: what makes the word untrusted at the offset, "" if nothing does.
    pub fn word_at(&mut self, w: Option<&Word>, off: usize) -> String {
        let Some(w) = w else { return String::new() };
        for e in &w.exprs {
            if let Some(what) = self.pred.eval(&format!("${{{{ {e} }}}}")) {
                return what;
            }
        }
        if self.refs && names_pull_ref(&w.value) {
            return w.value.clone();
        }
        for v in &w.vars {
            let d = self.var_at(v, off);
            if !d.is_empty() {
                return d;
            }
        }
        let s = self.s;
        for &c in &w.subs {
            for sw in &s.commands[c].words {
                let d = self.word_at(Some(sw), off);
                if !d.is_empty() {
                    return d;
                }
            }
        }
        String::new()
    }

    /// `cwdAt`: the directory (relative to the project, "" for its root) that commands of the script at the offset run
    /// in, starting from `dir`. `None` when a `cd` before the offset leaves it unknown.
    pub fn cwd_at(&self, dir: &str, off: usize) -> Option<String> {
        let mut dir = dir.to_string();
        for c in &self.s.commands {
            if c.loc.offset >= off {
                break;
            }
            match c.name.as_str() {
                "pushd" | "popd" => return None,
                "cd" => {
                    if c.cond || c.positional.len() != 1 || c.positional[0].dynamic() {
                        return None;
                    }
                    let target = &c.positional[0].value;
                    if target.is_empty()
                        || target == "-"
                        || target.starts_with('/')
                        || target.starts_with('~')
                        || target.starts_with('-')
                    {
                        return None;
                    }
                    dir = path_clean(&path_join(&dir, target));
                    if dir == "." {
                        dir = String::new();
                    }
                    if dir == ".." || dir.starts_with("../") {
                        return None;
                    }
                }
                _ => {}
            }
        }
        Some(dir)
    }

    /// `describe`: turns the "$NAME" that `commandNamesUntrusted` gives for a variable into where its value comes
    /// from.
    pub fn describe(&mut self, what: String, off: usize) -> String {
        if let Some(n) = what.strip_prefix('$') {
            let d = self.var_at(n, off);
            if !d.is_empty() {
                return d;
            }
        }
        what
    }

    /// `textValue`: judges the text of a here document. In an unquoted one the shell expands `$NAME` and `${NAME}`,
    /// which are resolved at the offset; a command substitution or arithmetic makes the value unknown.
    fn text_value(&mut self, text: &str, quoted: bool, off: usize) -> EnvValue {
        let what = literal_taint(text, self.pred);
        if !what.is_empty() {
            return EnvValue { what, unknown: false };
        }
        if quoted {
            return EnvValue::default();
        }
        let mut v = EnvValue::default();
        let b = text.as_bytes();
        let mut i = 0;
        while i < b.len() {
            if b[i] == b'\\' {
                i += 2;
                continue;
            }
            if b[i] != b'$' || i + 1 >= b.len() {
                i += 1;
                continue;
            }
            let mut rest = &b[i + 1..];
            if rest.starts_with(b"{{") {
                i += 1;
                continue; // an expression, judged above
            }
            if rest[0] == b'(' || rest[0] == b'`' {
                v.unknown = true;
                i += 1;
                continue;
            }
            let braced = rest.starts_with(b"{");
            if braced {
                rest = &rest[1..];
            }
            let mut n = 0;
            while n < rest.len()
                && (rest[n] == b'_' || rest[n].is_ascii_alphabetic() || (n > 0 && rest[n].is_ascii_digit()))
            {
                n += 1;
            }
            if n == 0 || (braced && (n >= rest.len() || rest[n] != b'}')) {
                // a parameter that is not a plain name (`$1`, `${#X}`) or has an operator (`${X:+main}`) does not
                // give the value of the variable: unknown, which neither clears a saved taint nor invents one
                if n > 0 || braced || b"0123456789@*#?!-$".contains(&b[i + 1]) {
                    v.unknown = true;
                }
                i += 1;
                continue;
            }
            let name = std::str::from_utf8(&rest[..n]).unwrap_or_default().to_string();
            let d = self.var_at(&name, off);
            if !d.is_empty() {
                return EnvValue { what: d, unknown: false };
            }
            i += 1;
        }
        if text.contains('`') {
            v.unknown = true;
        }
        v
    }
}

/// `path.Join` of two slash-separated paths.
fn path_join(a: &str, b: &str) -> String {
    if a.is_empty() { b.to_string() } else { format!("{a}/{b}") }
}

/// `path.Clean`: `/` on every platform, so that a `cd ..` out of the project is seen on Windows too.
fn path_clean(p: &str) -> String {
    gopath::slash_clean(p)
}

/// `gitCheckoutVerbs`: the git commands that put a revision in the working tree. A "fetch" is not one: it only
/// downloads objects, see [`first_work_tree`].
pub fn git_checkout_verb(v: &str) -> bool {
    matches!(v, "checkout" | "switch" | "pull" | "merge" | "cherry-pick" | "rebase" | "clone" | "reset" | "restore")
}

/// `workTreeVerbs`: the git commands that change the files in the working tree to a revision.
pub fn work_tree_verb(v: &str) -> bool {
    matches!(
        v,
        "checkout"
            | "switch"
            | "merge"
            | "cherry-pick"
            | "rebase"
            | "reset"
            | "restore"
            | "pull"
            | "read-tree"
            | "worktree"
    )
}

/// `firstWorkTree`: the index of the first command that changes the working tree, `None` if there is none.
pub fn first_work_tree(cmds: &[Command]) -> Option<usize> {
    cmds.iter().position(|c| c.name == "git" && work_tree_verb(c.verb()))
}

/// `fetchedNames`: the names a `git fetch` gives the revisions it downloads: FETCH_HEAD, and the destination of each
/// refspec (`pull/1/head:pr` names `pr`).
pub fn fetched_names(c: &Command) -> Vec<String> {
    let mut names = vec!["FETCH_HEAD".to_string()];
    for p in &c.positional {
        // the word may hold an expression before the colon (`pull/${{ github.event.number }}/head:pr`)
        if let Some(i) = p.raw.rfind(':')
            && i + 1 < p.raw.len()
            && !p.raw[i + 1..].contains(['$', '`'])
        {
            let d = &p.raw[i + 1..];
            let d = d.strip_prefix("refs/heads/").unwrap_or(d);
            names.push(d.trim_matches(['"', '\'']).to_string());
        }
    }
    names
}

/// `wordsName`: a word of the command is one of the names.
pub fn words_name(c: &Command, names: &[String]) -> bool {
    c.words.iter().any(|w| !w.dynamic() && names.contains(&w.value))
}

/// `scriptPath`: the file a command runs as a script of the repository: `./scripts/x.sh`, `bash scripts/x.sh`,
/// `sh ./x.sh`. "" for everything else, including a path that is computed or absolute.
pub fn script_path(c: &Command) -> String {
    if c.name == "bash" || c.name == "sh" {
        let Some(w) = c.positional.first() else { return String::new() };
        if w.dynamic() || w.value.starts_with('-') || w.value.starts_with('/') {
            return String::new();
        }
        return w.value.clone();
    }
    match &c.name_word {
        Some(nw) if !nw.dynamic() && nw.value.starts_with("./") => nw.value.clone(),
        _ => String::new(),
    }
}

/// `scriptWord`: the word of the command that names the script file it starts.
fn script_word(c: &Command) -> Option<&Arc<Word>> {
    if c.name == "bash" || c.name == "sh" {
        return c.positional.first();
    }
    c.name_word.as_ref()
}

/// `isPositional`: the name is a positional parameter or one of the lists of them.
fn is_positional(name: &str) -> bool {
    name == "@" || name == "*" || jactionlint_core::gofmt::go_atoi(name).is_ok()
}

/// `childBase`: the environment of the script that the command starts, see the invariant at the top of the module.
/// `inherited` is the environment of the process the parent runs in.
fn child_base(
    t: &mut RevTaint<'_, '_>,
    c: &Command,
    script: &Word,
    inherited: &HashMap<String, String>,
) -> HashMap<String, String> {
    let s = t.s;
    let mut exported: Vec<String> = inherited.keys().filter(|n| !is_positional(n)).cloned().collect();
    for a in &s.assignments {
        if let Some(ci) = a.cmd
            && s.commands[ci].decl
            && s.commands[ci].name == "export"
            && a.loc.offset < c.loc.offset
        {
            exported.push(a.name.clone());
        }
    }
    let mut base = HashMap::new();
    for n in exported {
        if let std::collections::hash_map::Entry::Vacant(e) = base.entry(n) {
            let v = t.var_at(e.key(), c.loc.offset);
            e.insert(v);
        }
    }
    for &ai in &c.assigns {
        // NAME=value ./script.sh: applied last
        let a = &s.assignments[ai];
        let v = t.word_at(a.value.as_ref(), c.loc.offset);
        base.insert(a.name.clone(), v);
    }
    let mut n = 0;
    for w in &c.words {
        if w.loc.offset <= script.loc.offset {
            continue;
        }
        n += 1;
        let d = t.word_at(Some(w), c.loc.offset);
        if !d.is_empty() {
            base.insert(n.to_string(), d.clone());
            base.insert("@".to_string(), d.clone());
            base.insert("*".to_string(), d);
        }
    }
    base
}

/// The script files and the composite actions of the project that the rule read, by path (`scripts` and `actions`
/// of the rule). `None` is remembered for one that cannot be followed.
#[derive(Default)]
pub struct Files {
    pub root: Option<String>,
    scripts: HashMap<String, Option<Arc<Script>>>,
    pub(super) actions: HashMap<String, Option<Arc<Workflow>>>,
}

impl Files {
    pub fn new(root: Option<&str>) -> Files {
        Files { root: root.map(str::to_string), ..Default::default() }
    }

    /// `readScript`: the script file that a command of the step starts, `None` when it is not one the rule may
    /// follow: it is missing, too large, not a regular file, outside the project or does not parse.
    pub fn read_script(&mut self, dir: &str, rel: &str) -> Option<Arc<Script>> {
        let root = self.root.clone().filter(|r| !r.is_empty())?;
        if rel.is_empty() {
            return None;
        }
        let path = gopath::join(&[&root, dir, rel]);
        if let Some(sc) = self.scripts.get(&path) {
            return sc.clone();
        }
        let sc = load_script(&root, &path).map(Arc::new);
        self.scripts.insert(path, sc.clone()); // a missing or unusable file is remembered as well
        sc
    }
}

/// `loadScript`.
fn load_script(root: &str, path: &str) -> Option<Script> {
    let real = fs::canonicalize(path).ok()?;
    let root = fs::canonicalize(root).ok()?;
    if !gopath::is_path_in_dir(&root.to_string_lossy(), &real.to_string_lossy()) {
        return None;
    }
    let md = fs::metadata(&real).ok()?;
    if !md.is_file() || md.len() > MAX_SCRIPT_SIZE {
        return None;
    }
    let b = fs::read(&real).ok()?;
    let text = String::from_utf8_lossy(&b);
    runscript::analyze(&text, "").ok()
}

/// `scriptChecksOut`: running the script puts untrusted code in the working tree: the revision, and what the script
/// runs after that ("" when it runs nothing, so a later step has to). `dir` is the directory the script runs in.
fn script_checks_out(
    files: &mut Files,
    p: &Preds,
    sc: &Script,
    base: HashMap<String, String>,
    num_base: Option<HashMap<String, String>>,
    dir: &str,
    depth: usize,
) -> Option<(String, String)> {
    let mut t = RevTaint::new(sc, base.clone(), Pred::Untrusted(p));
    if let Some(nb) = num_base {
        t.num = Some(Box::new(RevTaint::number(sc, nb, p)));
    }
    for (i, c) in sc.commands.iter().enumerate() {
        let env = if c.name == "git" || c.name == "gh" { t.names_of(c, c.loc.offset) } else { HashSet::new() };
        let mut at = i; // the command after which the code is in the working tree
        let mut found = p.command_checks_out_untrusted(c, &env, t.num.as_deref_mut()).map(|w| (w, String::new()));
        if found.is_none()
            && c.name == "git"
            && c.verb() == "fetch"
            && let Some(k) = first_work_tree(&sc.commands[i + 1..])
            && let Some(w) = p.command_names_untrusted(c, &env)
        {
            found = Some((w, String::new()));
            at = i + 1 + k;
        }
        if let Some((w, h)) = found.take() {
            found = Some((t.describe(w, c.loc.offset), h));
        }
        if found.is_none() && depth > 0 {
            found = follow_script(files, p, &mut t, c, &base, dir, depth - 1);
        }
        let Some((what, mut how)) = found else { continue };
        if how.is_empty()
            && let Some(d) = sc.commands[at + 1..].iter().find(|d| command_runs_code(d))
        {
            how = quote_name(d);
        }
        return Some((what, how));
    }
    None
}

/// `followScript`: follows a command that starts a script file of the project into the file. `dir` is the directory
/// the script that holds the command starts in.
pub fn follow_script(
    files: &mut Files,
    p: &Preds,
    t: &mut RevTaint<'_, '_>,
    c: &Command,
    inherited: &HashMap<String, String>,
    dir: &str,
    depth: usize,
) -> Option<(String, String)> {
    let rel = script_path(c);
    let sw = script_word(c)?;
    if rel.is_empty() {
        return None;
    }
    let cwd = t.cwd_at(dir, c.loc.offset)?;
    let child = files.read_script(&cwd, &rel)?;
    let num_base = match t.num.as_deref_mut() {
        Some(num) => {
            let nb = num.base.clone();
            Some(child_base(num, c, sw, &nb))
        }
        None => None,
    };
    let base = child_base(t, c, sw, inherited);
    script_checks_out(files, p, &child, base, num_base, &cwd, depth)
}

/// `envNameOf`: the variable that an entry of an environment file ("NAME=value") sets, "" if it is not one.
fn env_name_of(entry: &str) -> &str {
    let Some((name, _)) = entry.split_once('=') else { return "" };
    if name.is_empty() {
        return "";
    }
    for (i, r) in name.char_indices() {
        if r != '_' && !r.is_ascii_alphabetic() && !(i > 0 && r.is_ascii_digit()) {
            return "";
        }
    }
    name
}

/// `carryEnv`: records what the script writes to $GITHUB_ENV: the later steps of the job see it in their environment.
/// An unconditional write replaces what an earlier step wrote, a conditional one can only add. `echo` writes one
/// entry, that of its first word, whose value is all of its words; `printf` writes the entries of its format with the
/// arguments filled in.
pub fn carry_env(sc: &Script, t: &mut RevTaint<'_, '_>, step_cond: bool, into: &mut HashMap<String, String>) {
    // A value is untrusted, clean or unknown. Only a clean value replaces what an earlier step wrote: a value that
    // cannot be resolved (a command substitution, a format that is not understood) keeps it.
    let mut set = |name: &str, d: String, cond: bool, unknown: bool| {
        if d.is_empty() && (cond || unknown || step_cond) {
            return; // a step with an `if:` may not run
        }
        into.insert(name.to_string(), d);
    };
    for w in sc.writes_to(&["GITHUB_ENV"]) {
        if let Some(h) = w.heredoc {
            let cond = w.producers.first().is_none_or(|&p| sc.commands[p].cond);
            for (name, v) in heredoc_entries(h, t) {
                set(&name, v.what, cond, v.unknown);
            }
        }
        for &pi in &w.producers {
            let p = &sc.commands[pi];
            let words = &p.positional;
            if words.is_empty() {
                continue;
            }
            match p.name.as_str() {
                "echo" => {
                    let name = env_name_of(&words[0].value);
                    if name.is_empty() || words[0].value[..name.len()].contains('$') {
                        continue;
                    }
                    let (mut d, mut unknown) = (String::new(), false);
                    for word in words {
                        d = t.word_at(Some(word), p.loc.offset);
                        if !d.is_empty() {
                            break;
                        }
                        unknown = unknown || word.subst;
                    }
                    set(name, d, p.cond, unknown);
                }
                "printf" => {
                    let format = &words[0];
                    if !format.vars.is_empty() || format.subst || format.raw.contains('`') {
                        continue; // unknown what it writes: the earlier value stays
                    }
                    if !simple_format(&format.value) {
                        continue; // unknown what it writes: the earlier value stays
                    }
                    let args = &words[1..];
                    let segs: Vec<&str> = format.value.split("\\n").collect();
                    let count = |seg: &str| seg.replace("%%", "").matches('%').count();
                    let specs: usize = segs.iter().map(|s| count(s)).sum();
                    let mut passes = 1;
                    if specs > 0 && args.len() > specs {
                        passes = args.len().div_ceil(specs); // the format is reused while arguments are left
                    }
                    let mut next = 0;
                    for _ in 0..passes {
                        for seg in &segs {
                            let n = count(seg);
                            let used = &args[next.min(args.len())..(next + n).min(args.len())];
                            next += n;
                            let mut entry = seg.to_string();
                            if (seg.starts_with("%s") || seg.starts_with("%b")) && !used.is_empty() {
                                entry = format!("{}{}", used[0].value, &seg[2..]); // the line starts with the first argument
                            }
                            let name = env_name_of(&entry);
                            if name.is_empty() {
                                continue;
                            }
                            let (mut d, mut unknown) = (literal_taint(seg, t.pred), false);
                            for a in used {
                                if !d.is_empty() {
                                    break;
                                }
                                d = t.word_at(Some(a), p.loc.offset);
                                unknown = unknown || a.subst;
                            }
                            set(name, d, p.cond, unknown);
                        }
                    }
                }
                _ => {}
            }
        }
    }
}

/// `simpleFormat`: the printf format only has directives that take one argument and print it as is.
fn simple_format(f: &str) -> bool {
    let b = f.as_bytes();
    let mut i = 0;
    while i < b.len() {
        if b[i] != b'%' {
            i += 1;
            continue;
        }
        i += 1;
        if i >= b.len() || !b"sbqd%".contains(&b[i]) {
            return false;
        }
        i += 1;
    }
    true
}

/// `exprTaint`: what makes a text with `${{ }}` expressions untrusted, "" if nothing does.
fn expr_taint(mut text: &str, pred: Pred<'_>) -> String {
    loop {
        let Some(i) = text.find("${{") else { return String::new() };
        let Some(j) = text[i..].find("}}") else { return String::new() };
        if let Some(what) = pred.eval(&text[i..i + j + 2]) {
            return what;
        }
        text = &text[i + j + 2..];
    }
}

/// `literalTaint`: what makes the text untrusted without looking at shell variables: an expression for the head of a
/// pull request, or `refs/pull/`.
fn literal_taint(text: &str, pred: Pred<'_>) -> String {
    let what = expr_taint(text, pred);
    if !what.is_empty() {
        return what;
    }
    if names_pull_ref(text) {
        return text.to_string();
    }
    String::new()
}

/// `pullRefRe`: the short form of the ref of a pull request, `pull/<number>/head` and `pull/<number>/merge`, that git
/// accepts for `refs/pull/...`. The number can be a literal, a shell variable or an expression. The ref must start the
/// word or follow `:`, `+` or `=`, so `origin/pull/1/head` (a name below a remote) and a URL are not matched.
static PULL_REF_RE: LazyLock<Regex> = LazyLock::new(|| {
    Regex::new(r"(?:^|[^A-Za-z0-9_./-])pull/(?:\$\{\{[^}]*\}\}|[^/\t\n\f\r ])+/(?:head|merge)(?-u:\b)").unwrap()
});

/// `namesPullRef`: the text names a ref of a pull request: `refs/pull/...` or `pull/<number>/head`.
pub fn names_pull_ref(text: &str) -> bool {
    text.contains("refs/pull/") || PULL_REF_RE.is_match(text)
}

/// `envValue`: the value of an entry written to an environment file: what makes it untrusted, or unknown when it
/// cannot be resolved.
#[derive(Debug, Default)]
struct EnvValue {
    what: String,
    unknown: bool,
}

/// `heredocEntries`: the entries a here document writes to an environment file: `NAME=value` lines and `NAME<<DELIM`
/// blocks that end at a line that is DELIM.
fn heredoc_entries(h: &Heredoc, t: &mut RevTaint<'_, '_>) -> Vec<(String, EnvValue)> {
    // Go collects them in a map: a later entry of a name replaces an earlier one
    let mut out: Vec<(String, EnvValue)> = Vec::new();
    let mut put = |name: &str, v: EnvValue| {
        if let Some(e) = out.iter_mut().find(|e| e.0 == name) {
            e.1 = v;
        } else {
            out.push((name.to_string(), v));
        }
    };
    let lines: Vec<&str> = h.body.split('\n').collect();
    let mut i = 0;
    while i < lines.len() {
        let line = lines[i];
        if let Some((name, delim)) = line.split_once("<<")
            && !name.is_empty()
            && env_name_of(&format!("{name}=")) == name
        {
            let mut text = String::new();
            i += 1;
            while i < lines.len() && lines[i] != delim {
                text.push_str(lines[i]);
                text.push('\n');
                i += 1;
            }
            let v = t.text_value(&text, h.quoted, h.loc.offset);
            put(name, v);
            i += 1;
            continue;
        }
        let name = env_name_of(line);
        if !name.is_empty() {
            let v = t.text_value(line, h.quoted, h.loc.offset);
            put(name, v);
        }
        i += 1;
    }
    out
}

/// `envDescs`: describes the variables of an env block: where an untrusted value comes from, "" for a clean one.
pub fn env_descs(env: Option<&Env>, into: &mut HashMap<String, String>, pred: impl Fn(&Str) -> Option<String>) {
    let Some(env) = env else { return };
    for v in env.vars.iter().flat_map(|m| m.values()) {
        let d = if pred(&v.value).is_some() { format!("${}", v.name.value) } else { String::new() };
        into.insert(v.name.value.clone(), d);
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn directory_of_cd() {
        let cwd = |script: &str, dir: &str| {
            let s = runscript::analyze(&format!("{script}\ngit checkout x\n"), "").unwrap();
            let t = RevTaint::new(&s, HashMap::new(), Pred::Value);
            t.cwd_at(dir, s.commands.last().unwrap().loc.offset)
        };
        assert_eq!(cwd("cd a/b\ncd ..", "").as_deref(), Some("a"));
        assert_eq!(cwd("cd ./a/", "sub").as_deref(), Some("sub/a"));
        assert_eq!(cwd("cd a\ncd ..", "").as_deref(), Some(""));
        // out of the project
        assert_eq!(cwd("cd a\ncd ../../x", ""), None);
        assert_eq!(cwd("cd ..", ""), None);
    }

    #[test]
    fn pull_refs() {
        assert!(names_pull_ref("refs/pull/1/head"));
        assert!(names_pull_ref("pull/1/head:pr"));
        assert!(names_pull_ref("+pull/${{ github.event.number }}/merge"));
        assert!(names_pull_ref("pull/$PR/head"));
        assert!(!names_pull_ref("origin/pull/1/head"));
        assert!(!names_pull_ref("https://github.com/o/r/pull/1/head"));
    }

    #[test]
    fn formats_and_names() {
        assert!(simple_format("A=%s\\nB=%d%%"));
        assert!(!simple_format("A=%5s"));
        assert_eq!(env_name_of("FOO=bar"), "FOO");
        assert_eq!(env_name_of("1FOO=bar"), "");
        assert_eq!(env_name_of("FOO"), "");
    }

    #[test]
    fn taint_of_variables() {
        let s = runscript::analyze(
            "A=${{ github.event.pull_request.head.sha }}\nB=$A\nif x; then C=$A; fi\nB=clean\ngit checkout $B $C\n",
            "",
        )
        .unwrap();
        let mut t = RevTaint::new(&s, HashMap::new(), Pred::Value);
        let off = s.commands.last().unwrap().loc.offset;
        let mut names: Vec<String> = t.names(off).into_iter().collect();
        names.sort();
        assert_eq!(names, ["A", "C"]);
        assert_eq!(t.var_at("C", off), "github.event.pull_request.head.sha");
    }
}
