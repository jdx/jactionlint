//! The "ignores" list of the configuration (config_ignores.go): its entries, how they match a finding by the place in
//! the workflow where it is, and the findings about the entries themselves (expired-ignore, unused-ignore). The
//! bookkeeping over a run of the linter (which entries were used, which files were linted) belongs to the linter;
//! it calls [`ConfigIgnore::matches`], [`ConfigIgnore::expiry_finding`] and [`judge_unused`].

use std::collections::BTreeSet;

use jactionlint_core::Error;
use jactionlint_core::gofmt::{go_quote, quotes};
use jactionlint_workflow::ast::{Exec, Step, Str, Workflow, is_expr_assigned};
use jactionlint_yaml::{Kind, Node};

use crate::glob;
use crate::goregex::GoRegexp;
use crate::registry::{lookup_rule, rule_doc_url};
use crate::rules::suggest_rule_id;
use crate::uses::{SELF_REPOSITORY_USES_PREFIX, UsesKind, UsesPattern, UsesRef, canon_local_uses_spec, wildcard_match};

/// `ignoreExpiryWarning`: how many days before its "expires" date an entry is reported as about to expire.
pub const IGNORE_EXPIRY_WARNING_DAYS: i64 = 14;

pub(crate) const CONFIG_IGNORE_KEYS: &[&str] =
    &["rule", "file", "uses", "job", "step", "reason", "expires", "allow-unused"];

/// A day of the calendar, in UTC.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Default)]
pub struct Date {
    pub year: i64,
    pub month: u32,
    pub day: u32,
}

impl Date {
    /// `time.Parse("2006-01-02", s)`: four digits of the year, two of the month and two of the day, and a day which
    /// exists.
    pub fn parse(s: &str) -> Option<Date> {
        let b = s.as_bytes();
        if b.len() != 10 || b[4] != b'-' || b[7] != b'-' {
            return None;
        }
        let digits = |r: std::ops::Range<usize>| -> Option<u32> {
            let t = &s[r];
            t.bytes().all(|c| c.is_ascii_digit()).then(|| t.parse().ok())?
        };
        let (year, month, day) = (digits(0..4)? as i64, digits(5..7)?, digits(8..10)?);
        if !(1..=12).contains(&month) || day < 1 || day > days_in_month(year, month) {
            return None;
        }
        Some(Date { year, month, day })
    }

    /// The day of the time, given in seconds since the Unix epoch.
    pub fn from_unix(secs: i64) -> Date {
        let (year, month, day) = civil_from_days(secs.div_euclid(86400));
        Date { year, month, day }
    }

    /// Today, in UTC.
    pub fn today() -> Date {
        let secs =
            std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).map(|d| d.as_secs() as i64).unwrap_or(0);
        Date::from_unix(secs)
    }

    /// The number of days since 1970-01-01.
    pub fn days(&self) -> i64 {
        days_from_civil(self.year, self.month, self.day)
    }
}

impl std::fmt::Display for Date {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(f, "{:04}-{:02}-{:02}", self.year, self.month, self.day)
    }
}

fn days_in_month(y: i64, m: u32) -> u32 {
    match m {
        4 | 6 | 9 | 11 => 30,
        2 if (y % 4 == 0 && y % 100 != 0) || y % 400 == 0 => 29,
        2 => 28,
        _ => 31,
    }
}

fn days_from_civil(y: i64, m: u32, d: u32) -> i64 {
    let y = if m <= 2 { y - 1 } else { y };
    let era = y.div_euclid(400);
    let yoe = y - era * 400;
    let m = m as i64;
    let doy = (153 * (if m > 2 { m - 3 } else { m + 9 }) + 2) / 5 + d as i64 - 1;
    let doe = yoe * 365 + yoe / 4 - yoe / 100 + doy;
    era * 146097 + doe - 719468
}

fn civil_from_days(z: i64) -> (i64, u32, u32) {
    let z = z + 719468;
    let era = z.div_euclid(146097);
    let doe = z - era * 146097;
    let yoe = (doe - doe / 1460 + doe / 36524 - doe / 146096) / 365;
    let y = yoe + era * 400;
    let doy = doe - (365 * yoe + yoe / 4 - yoe / 100);
    let mp = (5 * doy + 2) / 153;
    let d = (doy - (153 * mp + 2) / 5 + 1) as u32;
    let m = if mp < 10 { mp + 3 } else { mp - 9 } as u32;
    (if m <= 2 { y + 1 } else { y }, m, d)
}

/// One entry of "ignores" (`ConfigIgnore`): findings of rules to accept, matched by the file, the job, the step and
/// the `uses:` value where they are, not by line.
#[derive(Debug, Clone, Default)]
pub struct ConfigIgnore {
    /// The rule IDs. At least one.
    pub rules: Vec<String>,
    /// A glob of the path of the file. Empty matches every file.
    pub file: String,
    /// A pattern of the `uses:` value of the step (or the called workflow of a job), a glob, or a `/regex/`.
    pub uses: String,
    /// The ID of the job, without regard to case.
    pub job: String,
    /// The "id" or the "name" of the step.
    pub step: String,
    pub reason: String,
    /// The last day (YYYY-MM-DD, UTC) the entry suppresses findings. Empty never expires.
    pub expires: String,
    /// The unused-ignore rule does not report the entry.
    pub allow_unused: bool,
    /// The config file the entry was read from.
    pub path: String,
    /// The position of the entry in the config file, 1-based.
    pub line: usize,
    pub column: usize,

    expires_date: Option<Date>,
    uses_pat: Option<UsesPattern>,
    uses_re: Option<GoRegexp>,
    uses_glob: bool,
}

impl ConfigIgnore {
    /// `UnmarshalYAML`: the entry from its node, checked.
    pub(crate) fn from_node(n: &Node) -> Result<ConfigIgnore, String> {
        if n.kind != Kind::Mapping {
            return Err(format!(
                "yaml: an item of \"ignores\" must be a mapping at line {}, column {}",
                n.line, n.column
            ));
        }
        let mut out = ConfigIgnore { line: n.line, column: n.column, ..Default::default() };
        for p in n.content.chunks(2).filter(|p| p.len() == 2) {
            let (k, v) = (&*p[0], &*p[1]);
            let str = || -> Result<String, String> {
                if v.kind != Kind::Scalar || v.tag == "!!null" {
                    return Err(format!(
                        "{} in \"ignores\" must be a string at line {}, column {}",
                        go_quote(&k.value),
                        v.line,
                        v.column
                    ));
                }
                Ok(v.value.clone())
            };
            let bad_rule = |at: &Node| {
                format!(
                    "\"rule\" in \"ignores\" must be a rule ID or a list of rule IDs at line {}, column {}",
                    at.line, at.column
                )
            };
            match k.value.as_str() {
                "rule" => match v.kind {
                    Kind::Scalar => out.rules = vec![v.value.clone()],
                    Kind::Sequence => {
                        for c in &v.content {
                            if c.kind != Kind::Scalar {
                                return Err(bad_rule(c));
                            }
                            out.rules.push(c.value.clone());
                        }
                    }
                    _ => return Err(bad_rule(v)),
                },
                "file" => out.file = str()?,
                "uses" => out.uses = str()?,
                "job" => out.job = str()?,
                "step" => out.step = str()?,
                "reason" => out.reason = str()?,
                "expires" => out.expires = str()?,
                "allow-unused" => {
                    if v.kind != Kind::Scalar || (v.value != "true" && v.value != "false") {
                        return Err(format!(
                            "\"allow-unused\" in \"ignores\" must be true or false at line {}, column {}",
                            v.line, v.column
                        ));
                    }
                    out.allow_unused = v.value == "true";
                }
                _ => {}
            }
        }
        out.validate().map_err(|e| format!("{e} at line {}, column {}", n.line, n.column))?;
        Ok(out)
    }

    /// `validate`: checks the entry and prepares the matchers.
    pub fn validate(&mut self) -> Result<(), String> {
        if self.rules.is_empty() {
            return Err("\"rule\" is required in an item of \"ignores\"".to_string());
        }
        for r in &self.rules {
            if lookup_rule(r).is_none() {
                return Err(format!("unknown rule ID {} in \"ignores\"{}", go_quote(r), suggest_rule_id(r)));
            }
        }
        if self.file.is_empty() && self.uses.is_empty() && self.job.is_empty() && self.step.is_empty() {
            return Err(format!(
                "an item of \"ignores\" for {} needs at least one of \"file\", \"uses\", \"job\" and \"step\". to turn the rule off everywhere, use \"rules\"",
                quotes(&self.rules)
            ));
        }
        if !self.file.is_empty() && !glob::validate_pattern(&self.file) {
            return Err(format!("invalid glob pattern {} in \"file\" of \"ignores\"", go_quote(&self.file)));
        }
        if !self.expires.is_empty() {
            self.expires_date = Some(Date::parse(&self.expires).ok_or_else(|| {
                format!(
                    "invalid date {} in \"expires\" of \"ignores\". write it as YYYY-MM-DD",
                    go_quote(&self.expires)
                )
            })?);
        }
        let u = &self.uses;
        if !u.is_empty() {
            if u.len() >= 2 && u.starts_with('/') && u.ends_with('/') {
                let re = GoRegexp::compile(&u[1..u.len() - 1]).map_err(|e| {
                    format!("invalid regular expression {} in \"uses\" of \"ignores\": {e}", go_quote(u))
                })?;
                self.uses_re = Some(re);
            } else {
                self.uses_pat = Some(UsesPattern::parse(u));
                self.uses_glob = u.contains('*');
            }
        }
        Ok(())
    }

    /// The last day of the entry, when it has one.
    pub fn expires_date(&self) -> Option<Date> {
        self.expires_date
    }

    /// `hasRule`.
    pub fn has_rule(&self, id: &str) -> bool {
        self.rules.iter().any(|r| r == id)
    }

    /// `expired`: whether the last day of the entry is before today.
    pub fn expired(&self, today: Date) -> bool {
        self.expires_date.is_some_and(|d| today > d)
    }

    /// `matchUses`: whether the pattern matches the value of a `uses:` key.
    pub fn match_uses(&self, value: &str) -> bool {
        if self.uses.is_empty() {
            return true;
        }
        if value.is_empty() {
            return false;
        }
        if let Some(re) = &self.uses_re {
            // A local path is also tried in the other spelling: "./x" and "$/x" name the same action
            if re.is_match(value) {
                return true;
            }
            if let Some(p) = canon_local_uses_spec(value) {
                let other = format!("{SELF_REPOSITORY_USES_PREFIX}{}", p.strip_prefix("./").unwrap_or(&p));
                return re.is_match(&p) || re.is_match(&other);
            }
            return false;
        }
        let r = UsesRef::parse(value);
        if self.uses_pat.as_ref().is_some_and(|p| p.matches(&r)) {
            return true;
        }
        if matches!(r.kind, UsesKind::Action | UsesKind::ReusableWorkflow) {
            return false; // a repository reference is judged by the pattern alone: its refs are case-sensitive
        }
        let pat = canon_local_uses_spec(&self.uses).unwrap_or_else(|| self.uses.clone());
        let value = if r.kind == UsesKind::Local { r.path.clone() } else { value.to_string() };
        if self.uses_glob {
            return wildcard_match(&pat.to_lowercase(), &value.to_lowercase());
        }
        jactionlint_core::gofmt::go_equal_fold(&pat, &value)
    }

    /// `someRuleRuns`: whether one of the rules of the entry could have reported anything in the run.
    pub fn some_rule_runs(&self, cfg: &crate::Config, online: bool, skipped: &BTreeSet<String>) -> bool {
        self.rules.iter().any(|id| cfg.rule_runs(id, online) && !skipped.contains(id))
    }

    /// `matchFile`: whether the glob matches the path, as given or relative to the root of the project (`rel`, empty
    /// when unknown).
    pub fn match_file(&self, path: &str, rel: &str) -> bool {
        if self.file.is_empty() {
            return true;
        }
        let slash = |p: &str| p.replace(std::path::MAIN_SEPARATOR, "/");
        glob::match_unvalidated(&self.file, &slash(path))
            || (!rel.is_empty() && glob::match_unvalidated(&self.file, &slash(rel)))
    }

    /// `matches`: whether the entry covers a finding of the rule at the scope.
    pub fn matches(&self, id: &str, sc: &IgnoreScope, path: &str, rel: &str) -> bool {
        if !self.has_rule(id) || !self.match_file(path, rel) {
            return false;
        }
        if !self.job.is_empty() && !jactionlint_core::gofmt::go_equal_fold(&self.job, &sc.job) {
            return false;
        }
        if !self.step.is_empty() && !(sc.has_step && (self.step == sc.step_id || self.step == sc.step_name)) {
            return false;
        }
        self.match_uses(&sc.uses)
    }

    /// `Snippet`: the entry as an item of "ignores", with the attributes which are set.
    pub fn snippet(&self) -> String {
        let mut lines: Vec<String> = Vec::new();
        match self.rules.len() {
            0 => {}
            1 => lines.push(format!("rule: {}", yaml_scalar(&self.rules[0]))),
            _ => {
                let quoted: Vec<String> = self.rules.iter().map(|r| yaml_scalar(r)).collect();
                lines.push(format!("rule: [{}]", quoted.join(", ")));
            }
        }
        for (k, v) in [
            ("file", &self.file),
            ("uses", &self.uses),
            ("job", &self.job),
            ("step", &self.step),
            ("reason", &self.reason),
            ("expires", &self.expires),
        ] {
            if !v.is_empty() {
                lines.push(format!("{k}: {}", yaml_scalar(v)));
            }
        }
        if self.allow_unused {
            lines.push("allow-unused: true".to_string());
        }
        let mut b = String::new();
        for (i, l) in lines.iter().enumerate() {
            b.push_str(if i == 0 { "- " } else { "  " });
            b.push_str(l);
            b.push('\n');
        }
        b
    }

    /// `errorAt`: a finding of the rule about the entry, at the entry in the config file.
    pub fn error_at(&self, id: &str, msg: String) -> Error {
        Error {
            id: id.to_string(),
            message: msg,
            line: self.line.max(1),
            column: self.column.max(1),
            kind: "ignore".to_string(),
            filepath: self.path.clone(),
            doc_url: rule_doc_url(id),
            ..Default::default()
        }
    }

    /// The finding of expired-ignore about the entry: that it expired (the boolean is false), or that it expires
    /// within [`IGNORE_EXPIRY_WARNING_DAYS`] (true; the linter reports it at most at the info level).
    pub fn expiry_finding(&self, today: Date) -> Option<(Error, bool)> {
        let exp = self.expires_date?;
        if self.expired(today) {
            return Some((
                self.error_at(
                    "expired-ignore",
                    format!(
                        "the ignore for {} expired on {} and no longer suppresses anything. fix the findings, or renew it with a new date in \"expires\"{}",
                        describe_ignore(self),
                        self.expires,
                        ignore_reason(self)
                    ),
                ),
                false,
            ));
        }
        let days = exp.days() - today.days();
        if days <= IGNORE_EXPIRY_WARNING_DAYS {
            return Some((
                self.error_at(
                    "expired-ignore",
                    format!(
                        "the ignore for {} expires on {} (in {days} days){}",
                        describe_ignore(self),
                        self.expires,
                        ignore_reason(self)
                    ),
                ),
                true,
            ));
        }
        None
    }

    /// The finding of unused-ignore about the entry.
    pub fn unused_finding(&self) -> Error {
        self.error_at(
            "unused-ignore",
            format!(
                "the ignore for {} did not suppress any finding. remove it from \"ignores\"{}",
                describe_ignore(self),
                ignore_reason(self)
            ),
        )
    }
}

/// `describeIgnore`: the rules and the attributes of the entry, for the messages.
pub fn describe_ignore(ig: &ConfigIgnore) -> String {
    let mut attrs = Vec::new();
    for (name, v) in [("file", &ig.file), ("job", &ig.job), ("step", &ig.step), ("uses", &ig.uses)] {
        if !v.is_empty() {
            attrs.push(format!("{name} {}", go_quote(v)));
        }
    }
    format!("{} ({})", quotes(&ig.rules), attrs.join(", "))
}

/// `ignoreReason`.
pub fn ignore_reason(ig: &ConfigIgnore) -> String {
    if ig.reason.is_empty() { String::new() } else { format!(" (reason: {})", ig.reason) }
}

/// `judgeUnused`: whether the entry can be judged unused: every file it could match was linted in the run. `covered`
/// are the absolute paths of the files of the project (`None` when the project is unknown), `linted` the ones which
/// were linted with the configuration, and `root` the root of the project.
pub fn judge_unused(
    ig: &ConfigIgnore,
    covered: Option<&BTreeSet<String>>,
    linted: &BTreeSet<String>,
    root: &str,
) -> bool {
    let Some(covered) = covered else { return false };
    for f in covered.iter().chain(linted.iter()) {
        let rel = if root.is_empty() { String::new() } else { crate::gopath::rel(root, f).unwrap_or_default() };
        if ig.match_file(f, &rel) && !linted.contains(f) {
            return false;
        }
    }
    true
}

/// `yamlScalar`: the string as yaml.v4 marshals it: plain when it reads back as the same string, else quoted.
///
/// It is in double quotes when it would read back as another type (or has control characters), and in single quotes
/// when it has characters which YAML gives a meaning. A string of several lines, which yaml.v4 writes as a literal
/// block, is written in double quotes here.
pub fn yaml_scalar(s: &str) -> String {
    if s.is_empty() || s.contains('\n') || s.chars().any(|c| c.is_control() || c == '\u{feff}') {
        return go_quote(s);
    }
    if s == "<<" {
        return "'<<'".to_string();
    }
    if jactionlint_yaml::resolve(s) != "!!str" {
        return go_quote(s);
    }
    const OLD_BOOLS: &[&str] =
        &["y", "Y", "yes", "Yes", "YES", "on", "On", "ON", "n", "N", "no", "No", "NO", "off", "Off", "OFF"];
    let b = s.as_bytes();
    let indicator_start = b",[]{}#&*!|>'\"%@`".contains(&b[0]);
    let block_indicator = b"-?:".contains(&b[0]) && (b.len() == 1 || b[1] == b' ' || b[1] == b'\t');
    let single = OLD_BOOLS.contains(&s)
        || s.starts_with("---")
        || s.starts_with("...")
        || indicator_start
        || block_indicator
        || s.contains(": ")
        || s.contains(" #")
        || s.ends_with(':')
        || s.starts_with(' ')
        || s.ends_with(' ');
    if single { format!("'{}'", s.replace('\'', "''")) } else { s.to_string() }
}

/// Where a line of a workflow is (`ignoreScope`): the job, the step and the `uses:` value there. Fields which cannot
/// be told are empty.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct IgnoreScope {
    pub job: String,
    pub step_id: String,
    pub step_name: String,
    pub uses: String,
    /// The line is inside exactly one step.
    pub has_step: bool,
}

#[derive(Debug, Clone)]
struct JobRange {
    start: usize,
    end: usize,
    id: String,
    uses: String,
    steps: Vec<StepRange>,
    ordered: bool,
    dead: bool,
}

#[derive(Debug, Clone)]
struct StepRange {
    start: usize,
    end: usize,
    id: String,
    name: String,
    uses: String,
    dead: bool,
    /// The index of the "parallel" step this step is in.
    parent: Option<usize>,
}

/// The line ranges of the jobs and the steps of a workflow (`scopeIndex`).
#[derive(Debug, Clone, Default)]
pub struct ScopeIndex {
    jobs: Vec<JobRange>,
    ordered: bool,
}

fn indent_of(l: &str) -> usize {
    l.len() - l.trim_start_matches([' ', '\t']).len()
}

/// `isSequenceItem`.
pub fn is_sequence_item(line: &str) -> bool {
    let t = line.trim_start_matches([' ', '\t']);
    t == "-" || t.starts_with("- ") || t.starts_with("-\t")
}

/// `isCommentOrBlank`.
pub fn is_comment_or_blank(line: &str) -> (bool, bool) {
    let t = line.trim();
    (t.starts_with('#'), t.is_empty())
}

/// `ignoreTargetEnd`: the 1-based last line of the block which starts at the 0-based line `i`: the line and the
/// lines nested under it.
pub fn ignore_target_end(lines: &[&str], i: usize) -> usize {
    let line = lines[i];
    let threshold = indent_of(line);
    let is_key = !is_sequence_item(line);
    let mut end = i + 1;
    for (j, l) in lines.iter().enumerate().skip(i + 1) {
        let (c, b) = is_comment_or_blank(l);
        if b || c {
            continue;
        }
        let ind = indent_of(l);
        if ind < threshold || (ind == threshold && !(is_key && is_sequence_item(l))) {
            break;
        }
        end = j + 1;
    }
    end
}

/// `lastStepEnd`.
fn last_step_end(lines: &[&str], i: usize) -> usize {
    let base = indent_of(lines[i]);
    let nested = if is_sequence_item(lines[i]) { base + 1 } else { base };
    let mut end = i + 1;
    for (j, l) in lines.iter().enumerate().skip(i + 1) {
        let (c, b) = is_comment_or_blank(l);
        if b || c {
            continue;
        }
        if indent_of(l) < nested {
            break;
        }
        end = j + 1;
    }
    end
}

/// `isStaticallyFalse`: the condition is the literal false (`if: false`, `if: ${{ false }}`, `if: ${{ !true }}`).
pub fn is_statically_false(s: Option<&Str>) -> bool {
    let Some(s) = s else { return false };
    let value = &s.value;
    let trimmed = value.trim();
    let text = if trimmed.starts_with("${{") {
        if !is_expr_assigned(value) {
            return false;
        }
        trimmed.strip_prefix("${{").unwrap_or(trimmed).strip_suffix("}}").unwrap_or(trimmed).to_string()
    } else if value.contains("${{") {
        return false;
    } else {
        trimmed.to_string()
    };
    let src = format!("{text}}}}}");
    let mut lexer = jactionlint_expr::ExprLexer::new(&src);
    match jactionlint_expr::ExprParser::new().parse(&mut lexer) {
        Ok(node) => eval_literal_bool(&node) == Some(false),
        Err(_) => false,
    }
}

/// `evalLiteralBool`: the value of an expression of boolean literals, `!`, `&&` and `||`, or `None` when unknown.
pub fn eval_literal_bool(n: &jactionlint_expr::ExprNode) -> Option<bool> {
    use jactionlint_expr::{ExprNode, LogicalOpKind};
    match n {
        ExprNode::Bool { value, .. } => Some(*value),
        ExprNode::NotOp { operand, .. } => eval_literal_bool(operand).map(|b| !b),
        ExprNode::LogicalOp { kind, left, right } => {
            let (l, r) = (eval_literal_bool(left), eval_literal_bool(right));
            match kind {
                LogicalOpKind::And if l == Some(false) || r == Some(false) => Some(false),
                LogicalOpKind::And if l == Some(true) && r == Some(true) => Some(true),
                LogicalOpKind::Or if l == Some(true) || r == Some(true) => Some(true),
                LogicalOpKind::Or if l == Some(false) && r == Some(false) => Some(false),
                _ => None,
            }
        }
        _ => None,
    }
}

/// `rangesOrdered`.
fn ranges_ordered(ranges: impl Iterator<Item = (usize, usize)>) -> bool {
    let mut prev_end = 0;
    for (s, e) in ranges {
        if s <= prev_end || e < s {
            return false;
        }
        prev_end = e;
    }
    true
}

/// `findRange`: the indexes of up to two ranges which contain the line.
fn find_range(ranges: &[(usize, usize)], ordered: bool, line: usize) -> Vec<usize> {
    if ordered {
        let i = ranges.partition_point(|(s, _)| *s <= line);
        if i > 0 && line <= ranges[i - 1].1 {
            return vec![i - 1];
        }
        return Vec::new();
    }
    ranges.iter().enumerate().filter(|(_, (s, e))| *s <= line && line <= *e).map(|(i, _)| i).take(2).collect()
}

impl ScopeIndex {
    /// `newScopeIndex`: the ranges of the jobs and the steps of the workflow in the source.
    pub fn new(w: &Workflow, src: &str) -> ScopeIndex {
        let lines: Vec<&str> = src.split('\n').map(|l| l.strip_suffix('\r').unwrap_or(l)).collect();
        let mut idx = ScopeIndex::default();
        for job in w.jobs.iter().flat_map(|j| j.values()) {
            let line = job.pos.line;
            if line < 1 || line > lines.len() {
                continue;
            }
            let mut jr = JobRange {
                start: line,
                end: ignore_target_end(&lines, line - 1),
                id: job.id.value.clone(),
                uses: job
                    .workflow_call
                    .as_ref()
                    .and_then(|c| c.uses.as_ref())
                    .map(|u| u.value.clone())
                    .unwrap_or_default(),
                steps: Vec::new(),
                ordered: false,
                dead: is_statically_false(job.if_.as_ref()),
            };
            if let Some(steps) = &job.steps {
                add_steps(&lines, &mut jr.steps, steps, jr.end, None, false);
            }
            jr.ordered = ranges_ordered(jr.steps.iter().map(|s| (s.start, s.end)));
            idx.jobs.push(jr);
        }
        idx.jobs.sort_by_key(|j| j.start);
        idx.ordered = ranges_ordered(idx.jobs.iter().map(|j| (j.start, j.end)));
        idx
    }

    fn job_at(&self, line: usize) -> Option<&JobRange> {
        let ranges: Vec<(usize, usize)> = self.jobs.iter().map(|j| (j.start, j.end)).collect();
        let found = find_range(&ranges, self.ordered, line);
        if found.len() == 1 { Some(&self.jobs[found[0]]) } else { None }
    }

    fn steps_at(j: &JobRange, line: usize) -> Vec<usize> {
        let ranges: Vec<(usize, usize)> = j.steps.iter().map(|s| (s.start, s.end)).collect();
        let mut steps = find_range(&ranges, j.ordered, line);
        if steps.len() > 1 {
            // the steps which contain the line, without the "parallel" steps whose children contain it as well
            let inn: Vec<usize> =
                (0..j.steps.len()).filter(|&i| j.steps[i].start <= line && line <= j.steps[i].end).collect();
            steps = inn.iter().copied().filter(|&i| !inn.iter().any(|&k| j.steps[k].parent == Some(i))).collect();
        }
        steps
    }

    /// `scopeAt`: the scope of a line.
    pub fn scope_at(&self, line: usize) -> IgnoreScope {
        let mut sc = IgnoreScope::default();
        let Some(j) = self.job_at(line) else { return sc };
        sc.job = j.id.clone();
        sc.uses = j.uses.clone();
        let steps = Self::steps_at(j, line);
        match steps.len() {
            0 => {}
            1 => {
                let st = &j.steps[steps[0]];
                sc.has_step = true;
                sc.step_id = st.id.clone();
                sc.step_name = st.name.clone();
                sc.uses = st.uses.clone();
            }
            _ => {
                sc.uses = String::new();
                sc.has_step = false;
            }
        }
        sc
    }

    /// `unreachableAt`: whether the line belongs to a job or a step which never runs.
    pub fn unreachable_at(&self, line: usize) -> bool {
        let Some(j) = self.job_at(line) else { return false };
        if j.dead {
            return true;
        }
        let steps = Self::steps_at(j, line);
        steps.len() == 1 && j.steps[steps[0]].dead
    }
}

fn add_steps(
    lines: &[&str],
    out: &mut Vec<StepRange>,
    steps: &[Step],
    limit: usize,
    parent: Option<usize>,
    parent_dead: bool,
) {
    for (i, step) in steps.iter().enumerate() {
        let line = step.pos.line;
        if line < 1 || line > lines.len() {
            continue;
        }
        let mut sr = StepRange {
            start: line,
            end: limit.min(last_step_end(lines, line - 1)),
            id: step.id.as_ref().map(|s| s.value.clone()).unwrap_or_default(),
            name: step.name.as_ref().map(|s| s.value.clone()).unwrap_or_default(),
            uses: String::new(),
            dead: false,
            parent,
        };
        // A step ends where the next one starts. The item of the next step may begin on the line before its first
        // key ("-" alone), which is not part of this step.
        if let Some(next) = steps[i + 1..].iter().find(|n| n.pos.line > line) {
            sr.end = next.pos.line - 1;
            if sr.end > sr.start && lines[sr.end - 1].trim() == "-" {
                sr.end -= 1;
            }
        }
        if sr.end < sr.start {
            sr.end = sr.start;
        }
        sr.dead = parent_dead || is_statically_false(step.if_.as_ref());
        if let Some(Exec::Action(a)) = &step.exec
            && let Some(u) = &a.uses
        {
            sr.uses = u.value.clone();
        }
        let (end, dead) = (sr.end, sr.dead);
        out.push(sr);
        if let Some(Exec::Parallel(g)) = &step.exec
            && parent.is_none()
            && let Some(children) = &g.steps
        {
            let me = out.len() - 1;
            add_steps(lines, out, children, end, Some(me), dead);
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn dates() {
        assert_eq!(Date::parse("2027-02-29"), None);
        assert_eq!(Date::parse("2028-02-29").unwrap().to_string(), "2028-02-29");
        assert_eq!(Date::parse("2027-1-01"), None);
        assert_eq!(Date::from_unix(0).to_string(), "1970-01-01");
        let d = Date::parse("2026-12-14").unwrap();
        assert_eq!(Date::from_unix(d.days() * 86400 + 3600), d);
    }

    #[test]
    fn yaml_scalars() {
        assert_eq!(yaml_scalar("unpinned-uses"), "unpinned-uses");
        assert_eq!(yaml_scalar("true"), "\"true\"");
        assert_eq!(yaml_scalar("2027-01-01"), "\"2027-01-01\"");
        assert_eq!(yaml_scalar("a: b"), "'a: b'");
        assert_eq!(yaml_scalar(".github/workflows/*.yml"), ".github/workflows/*.yml");
        assert_eq!(yaml_scalar("*"), "'*'");
        // the outputs of yaml.Marshal of yaml.v4
        for (s, want) in [
            ("", r#""""#),
            ("-x", "-x"),
            ("- x", "'- x'"),
            ("a #b", "'a #b'"),
            ("a#b", "a#b"),
            ("x'y", "x'y"),
            ("'x", "'''x'"),
            ("\"x", "'\"x'"),
            ("1.5", r#""1.5""#),
            ("null", r#""null""#),
            ("~", r#""~""#),
            ("@x", "'@x'"),
            ("x:", "'x:'"),
            (" x", "' x'"),
            ("?x", "?x"),
            (":x", ":x"),
            (",x", "',x'"),
            ("yes", "'yes'"),
            ("on", "'on'"),
            ("0x1F", r#""0x1F""#),
            ("v1.2", "v1.2"),
            ("actions/checkout@v4", "actions/checkout@v4"),
            ("a\tb", r#""a\tb""#),
            ("---", "'---'"),
            ("-", "'-'"),
            ("-1", r#""-1""#),
            (".inf", r#"".inf""#),
            ("a{b}", "a{b}"),
            ("<<", "'<<'"),
        ] {
            assert_eq!(yaml_scalar(s), want, "{s:?}");
        }
    }
}
