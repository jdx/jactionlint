//! The port of rule_runner_label.go: the labels of `runs-on`, which must be labels of GitHub-hosted runners, of
//! self-hosted runners or of a hosted-runner provider, and must not name two different images.

#[cfg(test)]
use std::sync::Arc;
use std::sync::LazyLock;
use std::time::SystemTime;

use jactionlint_config::Config;
use jactionlint_core::gofmt::{go_equal_fold, go_quote, go_to_lower, quotes};
use jactionlint_data::runner_labels::{
    Day, RunnerLabelRetirement, RunnerOsCompat, compat, default_runner_os_compat, github_hosted_runner_labels,
    runner_label_retirement_of, runner_provider_of, self_hosted_runner_preset_os_labels,
    self_hosted_runner_preset_other_labels,
};
use jactionlint_expr::{ExprLexer, ExprNode, ExprParser};
use jactionlint_workflow::ast::{Job, Matrix, RawYamlValue, Str, contains_expression, go_space};

use crate::pass::{Pass, VisitResult};
use crate::rule::{ActionScope, Rule, RuleBase, RuleFactory};
use crate::rules::runner_label_concat::{MatrixLabel, concatenated_matrix_labels};
use crate::support::helpers::larger_runner_compat;
use crate::support::matrix::overwritten_include_values;

/// The configuration which stands for none (a nil `*Config` of v2): the default profile and no rule settings.
pub(crate) fn config_or_default(c: Option<&Config>) -> &Config {
    static D: LazyLock<Config> = LazyLock::new(Config::default);
    c.unwrap_or(&D)
}

/// The image of a label of a job, the label, and the key and the value of the matrix the label is made of.
type RegisteredLabel = (RunnerOsCompat, Str, Option<(String, String)>);

/// `RuleRunnerLabel`: checks the runner labels of `runs-on`. There are two types of runners, GitHub-hosted runners
/// (https://docs.github.com/en/actions/using-github-hosted-runners/about-github-hosted-runners) and self-hosted
/// runners (https://docs.github.com/en/actions/hosting-your-own-runners/using-self-hosted-runners-in-a-workflow).
pub struct RuleRunnerLabel {
    base: RuleBase,
    /// The images of the labels checked so far for the job, with the first label of each, and the key and the value
    /// of the matrix the label is made of. v2 keeps them in a map and reports a conflict with one of them at random;
    /// the port keeps the order of the labels.
    compats: Option<Vec<RegisteredLabel>>,
    /// The labels of the job being checked have "self-hosted". Its other labels are chosen by whoever runs the runner,
    /// so an unknown one is not a mistake.
    self_hosted: bool,
    /// The current time, which decides whether the retirement of a label has happened. `None` is the clock.
    pub(crate) now: Option<SystemTime>,
}

impl Default for RuleRunnerLabel {
    fn default() -> RuleRunnerLabel {
        RuleRunnerLabel::new()
    }
}

impl RuleRunnerLabel {
    pub fn new() -> RuleRunnerLabel {
        RuleRunnerLabel {
            base: RuleBase::new(
                "runner-label",
                "Checks for GitHub-hosted and preset self-hosted runner labels in \"runs-on:\"",
            ),
            compats: None,
            self_hosted: false,
            now: None,
        }
    }

    fn current_day(&self) -> Day {
        Day::of(self.now.unwrap_or_else(SystemTime::now))
    }

    /// `retiredLabel`: the retirement of the label when GitHub has removed it by now.
    fn retired_label(&self, label: &str) -> Option<&'static RunnerLabelRetirement> {
        runner_label_retirement_of(label).filter(|r| r.is_retired(self.current_day()))
    }

    /// `availableRunnerLabels`: the default labels of GitHub-hosted runners which exist now.
    fn available_runner_labels(&self) -> Vec<&'static str> {
        github_hosted_runner_labels().iter().copied().filter(|l| self.retired_label(l).is_none()).collect()
    }

    fn check_label_and_conflict(&mut self, l: &Str, m: Option<&Matrix>) {
        if l.contains_expression() {
            let ss = matrix_labels_with_values(l, m);
            let mut cs: Vec<RunnerOsCompat> = ss.iter().map(|s| self.verify_runner_label(&s.label)).collect();
            self.check_combi_compat(&mut cs, &ss);
            return;
        }
        let comp = self.verify_runner_label(l);
        self.check_compat(comp, l);
    }

    fn check_label(&mut self, l: &Str, m: Option<&Matrix>) {
        if l.contains_expression() {
            for s in try_to_get_labels_in_matrix(l, m) {
                self.verify_runner_label(&s);
            }
            return;
        }
        self.verify_runner_label(l);
    }

    fn invalid_pattern(&mut self, label: &Str, k: &str) {
        self.base.report_id(
            "invalid-label-pattern",
            label.pos,
            format!(
                "label pattern {} is an invalid glob. kindly check list of labels in jactionlint.yaml config file: {}",
                go_quote(k),
                ERR_BAD_PATTERN
            ),
        );
    }

    fn verify_runner_label(&mut self, label: &Str) -> RunnerOsCompat {
        let l = label.value.as_str();
        let known = self.known_labels();

        if self.is_strict() {
            // Only the labels listed in the config are allowed. Built-in labels are accepted only when listed.
            for k in &known {
                match path_match(k, l) {
                    Err(()) => {
                        self.invalid_pattern(label, k);
                        return compat::INVALID;
                    }
                    Ok(true) => return default_runner_os_compat(&go_to_lower(l)).unwrap_or(compat::INVALID),
                    Ok(false) => {}
                }
            }
            self.base.report_id(
                "unknown-runner-label",
                label.pos,
                format!(
                    "label {} is not allowed. only the labels listed in \"self-hosted-runner.labels\" of jactionlint.yaml config file are allowed because \"self-hosted-runner.strict-labels\" is enabled. allowed labels are {}",
                    go_quote(&label.value),
                    quotes(&known)
                ),
            );
            return compat::INVALID;
        }

        let retired = self.retired_label(l);
        if let Some(c) = default_runner_os_compat(&go_to_lower(l))
            && retired.is_none()
        {
            return c;
        }

        if self_hosted_runner_preset_other_labels().iter().any(|p| go_equal_fold(l, p)) {
            return compat::INVALID;
        }

        if let Some(c) = larger_runner_compat(l)
            && retired.is_none()
        {
            return c;
        }

        for k in &known {
            match path_match(k, l) {
                Err(()) => {
                    self.invalid_pattern(label, k);
                    return compat::INVALID;
                }
                Ok(true) => return compat::INVALID,
                Ok(false) => {}
            }
        }

        if runner_provider_of(l, self.providers().as_deref()).is_some() {
            return compat::INVALID; // a label of a hosted-runner provider, which is not in the table of GitHub
        }

        if self.self_hosted {
            return compat::INVALID; // a label of the runner of its owner
        }

        if let Some(r) = retired {
            self.base.report_id(
                "unknown-runner-label",
                label.pos,
                format!(
                    "label {} is unknown. GitHub retired it on {}, so a job on it never gets a runner. use {} instead ({}). if it is a custom label for self-hosted runner, set list of labels in jactionlint.yaml config file",
                    go_quote(&label.value),
                    r.retired,
                    r.use_text(),
                    r.source
                ),
            );
            return compat::INVALID;
        }

        let mut all: Vec<&str> = self.available_runner_labels();
        all.extend(self_hosted_runner_preset_other_labels());
        all.extend(self_hosted_runner_preset_os_labels());
        all.extend(known.iter().map(String::as_str));
        self.base.report_id(
            "unknown-runner-label",
            label.pos,
            format!(
                "label {} is unknown. available labels are {}. if it is a custom label for self-hosted runner, set list of labels in jactionlint.yaml config file",
                go_quote(&label.value),
                quotes(&all)
            ),
        );
        compat::INVALID
    }

    /// Reports the first label registered before which conflicts with the label. `from` is the key and the value of
    /// the matrix which the label is made of: a label made of another value of the same key is in another job.
    fn check_conflict(&mut self, comp: RunnerOsCompat, label: &Str, from: Option<&(String, String)>) -> bool {
        let other_job = |f: &Option<(String, String)>| match (f, from) {
            (Some((k1, v1)), Some((k2, v2))) => k1 == k2 && v1 != v2,
            _ => false,
        };
        let conflict =
            self.compats.iter().flatten().find(|(c, _, f)| c & comp == 0 && !other_job(f)).map(|(_, l, _)| l.clone());
        if let Some(l) = conflict {
            self.base.report_id(
                "conflicting-runner-labels",
                label.pos,
                format!(
                    "label {} conflicts with label {} defined at {}. note: to run your job on each workers, use matrix",
                    go_quote(&label.value),
                    go_quote(&l.value),
                    l.pos
                ),
            );
            return false;
        }
        true
    }

    fn register(&mut self, comp: RunnerOsCompat, label: &Str, from: Option<(String, String)>) {
        let compats = self.compats.get_or_insert_with(Vec::new);
        if !compats.iter().any(|(c, _, f)| *c == comp && *f == from) {
            compats.push((comp, label.clone(), from));
        }
    }

    fn check_compat(&mut self, comp: RunnerOsCompat, label: &Str) {
        if comp == compat::INVALID || !self.check_conflict(comp, label, None) {
            return;
        }
        self.register(comp, label, None);
    }

    fn check_combi_compat(&mut self, comps: &mut [RunnerOsCompat], labels: &[MatrixLabel]) {
        for (i, c) in comps.iter_mut().enumerate() {
            let from = (labels[i].key.clone(), labels[i].value.clone());
            if *c != compat::INVALID && !self.check_conflict(*c, &labels[i].label, Some(&from)) {
                // Overwrite the compatibility value with INVALID at a conflicting label not to register the label
                *c = compat::INVALID;
            }
        }
        for (i, c) in comps.iter().enumerate() {
            if *c != compat::INVALID {
                self.register(*c, &labels[i].label, Some((labels[i].key.clone(), labels[i].value.clone())));
            }
        }
    }

    fn known_labels(&self) -> Vec<String> {
        self.base.config().and_then(|c| c.self_hosted_runner.labels.clone()).unwrap_or_default()
    }

    /// `getProviders`: the providers whose labels are accepted: `None` means all of them.
    fn providers(&self) -> Option<Vec<String>> {
        self.base.config().and_then(|c| c.self_hosted_runner.providers.clone())
    }

    fn is_strict(&self) -> bool {
        self.base.config().is_some_and(|c| c.self_hosted_runner.strict_labels)
    }
}

/// `tryToGetLabelsInMatrix`: the labels which the matrix gives to a label with an expression, with the positions of
/// the values.
pub(crate) fn try_to_get_labels_in_matrix(label: &Str, m: Option<&Matrix>) -> Vec<Str> {
    matrix_labels_with_values(label, m).into_iter().map(|l| l.label).collect()
}

/// [`try_to_get_labels_in_matrix`] with the key and the value of the matrix each label is made of.
fn matrix_labels_with_values(label: &Str, m: Option<&Matrix>) -> Vec<MatrixLabel> {
    let Some(m) = m else { return Vec::new() };

    // Only when the form of "${{...}}", evaluate the expression
    if !label.is_expression_assigned() {
        return concatenated_matrix_labels(label, m);
    }

    let l = label.value.trim_matches(go_space);
    let Ok(expr) = ExprParser::new().parse(&mut ExprLexer::new(&l[3..])) else { return Vec::new() };
    let ExprNode::ObjectDeref { receiver, property } = &expr else { return Vec::new() };
    let ExprNode::Variable { name, .. } = receiver.as_ref() else { return Vec::new() };
    if name != "matrix" {
        return Vec::new();
    }

    let mut labels = Vec::new();
    let key = go_to_lower(property);
    let mut add = |v: &RawYamlValue| {
        if let RawYamlValue::String { value, pos, .. } = v
            && !contains_expression(value)
        {
            labels.push(MatrixLabel {
                label: Str { value: value.clone(), pos: *pos, ..Default::default() },
                key: key.clone(),
                value: value.clone(),
            });
        }
    };
    if let Some(row) = m.rows.as_ref().and_then(|r| r.get(property)) {
        row.values.iter().for_each(&mut add);
    }
    if let Some(inc) = &m.include {
        // A value which later entries replace in every job it is added to is no label
        let replaced = overwritten_include_values(m, property);
        for (i, combi) in inc.combinations.iter().enumerate() {
            if let Some(a) = combi.assigns.as_ref().and_then(|a| a.get(property))
                && !replaced.contains(&i)
            {
                add(&a.value);
            }
        }
    }
    labels
}

impl Pass for RuleRunnerLabel {
    fn visit_job_pre(&mut self, n: &Job) -> VisitResult {
        let Some(runs_on) = &n.runs_on else { return Ok(()) };
        let m = n.strategy.as_ref().and_then(|s| s.matrix.as_ref());
        let labels = runs_on.labels.as_deref().unwrap_or_default();

        self.self_hosted = labels.iter().any(|l| go_equal_fold(&l.value, "self-hosted"));
        // A matrix value which is all of runs-on makes one job each: "self-hosted" in the matrix does not make the job
        // of the other values self-hosted. Only the value of a label which is next to others is a label of the same
        // job.
        if runs_on.labels_expr.is_none() && labels.len() > 1 {
            for label in labels {
                if try_to_get_labels_in_matrix(label, m).iter().any(|l| go_equal_fold(&l.value, "self-hosted")) {
                    self.self_hosted = true;
                }
            }
        }

        if labels.len() == 1 {
            self.check_label(&labels[0], m);
        } else {
            self.compats = Some(Vec::new());
            if let Some(e) = &runs_on.labels_expr {
                self.check_label_and_conflict(e, m);
            } else {
                for label in labels {
                    self.check_label_and_conflict(label, m);
                }
            }
            self.compats = None;
        }
        self.self_hosted = false;
        Ok(())
    }
}

impl Rule for RuleRunnerLabel {
    fn base(&self) -> &RuleBase {
        &self.base
    }
    fn base_mut(&mut self) -> &mut RuleBase {
        &mut self.base
    }
}

/// The factory of the rule, which `rule::PORTED` lists.
pub static FACTORY: RuleFactory = RuleFactory {
    name: "runner-label",
    ids: &["conflicting-runner-labels", "invalid-label-pattern", "unknown-runner-label"],
    action: ActionScope::NotApplicable,
    action_except: &[],
    new: |env| {
        let mut r = RuleRunnerLabel::new();
        r.now = env.now;
        vec![Box::new(r)]
    },
};

/// The text of `path.ErrBadPattern`.
pub(crate) const ERR_BAD_PATTERN: &str = "syntax error in pattern";

/// Decodes the character at the byte offset like `utf8.DecodeRuneInString`: an invalid byte is U+FFFD of width 1, and
/// the end of the input is U+FFFD of width 0.
fn decode_rune(b: &[u8]) -> (char, usize) {
    if b.is_empty() {
        return ('\u{fffd}', 0);
    }
    for w in 1..=b.len().min(4) {
        if let Ok(s) = std::str::from_utf8(&b[..w])
            && let Some(c) = s.chars().next()
        {
            return (c, w);
        }
    }
    ('\u{fffd}', 1)
}

/// `path.Match` of Go: whether the name matches the shell pattern, or `Err` (`ErrBadPattern`) when the pattern is
/// malformed. `*` matches any sequence of characters but `/`, `?` one character but `/`, `[...]` a class (`[^...]`
/// negated) and `\` escapes the next character.
pub(crate) fn path_match(pattern: &str, name: &str) -> Result<bool, ()> {
    let mut pattern = pattern.as_bytes();
    let mut name = name.as_bytes();
    'pattern: while !pattern.is_empty() {
        let (star, chunk, rest) = scan_chunk(pattern);
        pattern = rest;
        if star && chunk.is_empty() {
            // Trailing * matches rest of string unless it has a /
            return Ok(!name.contains(&b'/'));
        }
        // Look for match at current position
        let r = match_chunk(chunk, name);
        // if we're the last chunk, make sure we've exhausted the name otherwise we'll give a false result even if we
        // could still match using the star
        if let Ok(Some(t)) = r
            && (t.is_empty() || !pattern.is_empty())
        {
            name = t;
            continue;
        }
        r?;
        if star {
            // Look for match skipping i+1 bytes. Cannot skip /
            let mut i = 0;
            while i < name.len() && name[i] != b'/' {
                if let Some(t) = match_chunk(chunk, &name[i + 1..])? {
                    // if we're the last chunk, make sure we exhausted the name
                    if !(pattern.is_empty() && !t.is_empty()) {
                        name = t;
                        continue 'pattern;
                    }
                }
                i += 1;
            }
        }
        // Before returning false with no error, check that the remainder of the pattern is syntactically valid
        while !pattern.is_empty() {
            let (_, chunk, rest) = scan_chunk(pattern);
            pattern = rest;
            match_chunk(chunk, b"")?;
        }
        return Ok(false);
    }
    Ok(name.is_empty())
}

/// `scanChunk`: the next segment of the pattern, which is a string without star possibly preceded by a star.
fn scan_chunk(mut pattern: &[u8]) -> (bool, &[u8], &[u8]) {
    let mut star = false;
    while let [b'*', rest @ ..] = pattern {
        pattern = rest;
        star = true;
    }
    let mut in_range = false;
    let mut i = 0;
    while i < pattern.len() {
        match pattern[i] {
            b'\\' => {
                // error check handled in match_chunk: bad pattern
                if i + 1 < pattern.len() {
                    i += 1;
                }
            }
            b'[' => in_range = true,
            b']' => in_range = false,
            b'*' if !in_range => return (star, &pattern[..i], &pattern[i..]),
            _ => {}
        }
        i += 1;
    }
    (star, pattern, b"")
}

/// `matchChunk`: whether the chunk matches the beginning of `s`, with the rest of `s` when it does.
fn match_chunk<'s>(mut chunk: &[u8], mut s: &'s [u8]) -> Result<Option<&'s [u8]>, ()> {
    // After the match fails, the loop continues on processing the chunk, checking that the pattern is well-formed
    // but no longer reading s
    let mut failed = false;
    while !chunk.is_empty() {
        failed = failed || s.is_empty();
        match chunk[0] {
            b'[' => {
                // character class
                let mut r = '\0';
                if !failed {
                    let (c, n) = decode_rune(s);
                    r = c;
                    s = &s[n..];
                }
                chunk = &chunk[1..];
                // possibly negated
                let mut negated = false;
                if chunk.first() == Some(&b'^') {
                    negated = true;
                    chunk = &chunk[1..];
                }
                // parse all ranges
                let mut matched = false;
                let mut nrange = 0;
                loop {
                    if chunk.first() == Some(&b']') && nrange > 0 {
                        chunk = &chunk[1..];
                        break;
                    }
                    let (lo, rest) = get_esc(chunk)?;
                    chunk = rest;
                    let mut hi = lo;
                    if chunk[0] == b'-' {
                        let (h, rest) = get_esc(&chunk[1..])?;
                        hi = h;
                        chunk = rest;
                    }
                    matched = matched || (lo <= r && r <= hi);
                    nrange += 1;
                }
                failed = failed || matched == negated;
            }
            b'?' => {
                if !failed {
                    failed = s[0] == b'/';
                    let (_, n) = decode_rune(s);
                    s = &s[n..];
                }
                chunk = &chunk[1..];
            }
            c => {
                let c = if c == b'\\' {
                    chunk = &chunk[1..];
                    if chunk.is_empty() {
                        return Err(());
                    }
                    chunk[0]
                } else {
                    c
                };
                if !failed {
                    failed = c != s[0];
                    s = &s[1..];
                }
                chunk = &chunk[1..];
            }
        }
    }
    Ok(if failed { None } else { Some(s) })
}

/// `getEsc`: a character of a class, possibly escaped.
fn get_esc(mut chunk: &[u8]) -> Result<(char, &[u8]), ()> {
    if chunk.is_empty() || chunk[0] == b'-' || chunk[0] == b']' {
        return Err(());
    }
    if chunk[0] == b'\\' {
        chunk = &chunk[1..];
        if chunk.is_empty() {
            return Err(());
        }
    }
    let (r, n) = decode_rune(chunk);
    let invalid = r == '\u{fffd}' && n == 1;
    let rest = &chunk[n..];
    if invalid || rest.is_empty() {
        return Err(());
    }
    Ok((r, rest))
}

/// The configuration of a test: the YAML of a config file, `""` for none.
#[cfg(test)]
pub(crate) fn test_config(yaml: &str) -> Option<Arc<Config>> {
    if yaml.is_empty() {
        return None;
    }
    Some(Arc::new(jactionlint_config::parse_config(yaml.as_bytes()).expect("the configuration of the test is valid")))
}

/// Runs the rules of the factories on the workflow as the linter does for the findings of one rule: with the
/// configuration and the time, keeping the findings whose rule is enabled.
#[cfg(test)]
pub(crate) fn lint_with(
    factories: &[&RuleFactory],
    cfg: Option<Arc<Config>>,
    now: Option<SystemTime>,
    src: &str,
) -> Vec<jactionlint_core::Error> {
    use crate::pass::Visitor;
    use crate::rule::RuleEnv;
    let (w, errs) = jactionlint_workflow::parse(src);
    assert!(errs.is_empty(), "{errs:?}");
    let w = w.unwrap();
    let mut env = RuleEnv::new("test.yaml", src.as_bytes(), ".");
    env.config = cfg.clone();
    env.now = now;
    let mut rules: Vec<Box<dyn Rule>> = factories.iter().flat_map(|f| (f.new)(&mut env)).collect();
    for r in rules.iter_mut() {
        if let Some(c) = &cfg {
            r.base_mut().set_config(c.clone());
        }
    }
    {
        let mut v = Visitor::new();
        for r in rules.iter_mut() {
            v.add_pass(r.as_mut());
        }
        v.visit(&w).unwrap();
    }
    let c = config_or_default(cfg.as_deref());
    let mut all: Vec<_> =
        rules.iter_mut().flat_map(|r| r.base_mut().take_errs()).filter(|e| c.rule_enabled(&e.id)).collect();
    all.sort_by(jactionlint_core::error::compare);
    all
}

/// The time at the start of the day `YYYY-MM-DD`, in UTC.
#[cfg(test)]
pub(crate) fn test_day(day: &str) -> SystemTime {
    let d = Day::parse(day).unwrap();
    let mut t = SystemTime::UNIX_EPOCH;
    while Day::of(t) < d {
        t += std::time::Duration::from_secs(86_400);
    }
    t
}

#[cfg(test)]
mod tests {
    use super::*;
    use jactionlint_config::Config;
    use jactionlint_workflow::ast::{MatrixRow, Pos, Runner, Strategy};

    fn run(labels: &[&str], matrix: Option<&[&str]>, known: Option<&[&str]>, strict: bool) -> Vec<String> {
        let mk = |l: &str| Str { value: l.to_string(), ..Default::default() };
        let mut node = Job {
            runs_on: Some(Runner { labels: Some(labels.iter().map(|l| mk(l)).collect()), ..Default::default() }),
            ..Default::default()
        };
        if let Some(mvs) = matrix {
            let row = MatrixRow {
                name: Some(mk("os")),
                values: mvs
                    .iter()
                    .map(|v| RawYamlValue::String {
                        value: v.to_string(),
                        string_tag: false,
                        pos: Pos::default(),
                        str: None,
                    })
                    .collect(),
                expression: None,
            };
            let mut matrix = Matrix { rows: Some(Default::default()), ..Default::default() };
            matrix.rows.as_mut().unwrap().insert("os".to_string(), row);
            node.strategy = Some(Strategy {
                matrix: Some(matrix),
                expression: None,
                fail_fast: None,
                max_parallel: None,
                pos: Pos::default(),
            });
        }
        let mut rule = RuleRunnerLabel::new();
        // macos-14 and ubuntu-22.04 are retired on a known day: these cases are about the labels of a day before that
        rule.now = Some(test_day("2026-10-13"));
        let mut cfg = Config::default();
        cfg.self_hosted_runner.labels = known.map(|k| k.iter().map(|s| s.to_string()).collect());
        cfg.self_hosted_runner.strict_labels = strict;
        rule.base.set_config(Arc::new(cfg));
        rule.visit_job_pre(&node).unwrap();
        rule.base.take_errs().iter().map(|e| e.message.clone()).collect()
    }

    fn check(what: &str, have: Vec<String>, want: &[&str]) {
        assert_eq!(have.len(), want.len(), "{what}: {have:?}");
        for (h, w) in have.iter().zip(want) {
            assert!(h.contains(w), "{what}: {w:?} is not in {h:?}");
        }
    }

    #[test]
    fn check_labels() {
        type Case<'a> = (&'a str, &'a [&'a str], Option<&'a [&'a str]>, Option<&'a [&'a str]>, &'a [&'a str]);
        let cases: &[Case] = &[
            ("simple GH-hosted Linux runner label", &["ubuntu-24.04"], None, None, &[]),
            ("simple GH-hosted Windows runner label", &["windows-latest"], None, None, &[]),
            ("simple GH-hosted Windows 11 VS 2026 Arm runner label", &["windows-11-vs2026-arm"], None, None, &[]),
            ("simple GH-hosted macOS runner label", &["macos-14"], None, None, &[]),
            ("simple GH-hosted runner label in upper case", &["macOS-14"], None, None, &[]),
            ("self-hosted Linux runner", &["self-hosted", "linux"], None, None, &[]),
            (
                "self-hosted all Linux runner labels",
                &["self-hosted", "linux", "ubuntu-24.04", "ubuntu-latest"],
                None,
                None,
                &[],
            ),
            (
                "self-hosted all macOS runner labels",
                &["self-hosted", "macOS", "macOS-latest", "macOS-26"],
                None,
                None,
                &[],
            ),
            (
                "self-hosted all Windows runner labels",
                &["self-hosted", "windows", "windows-latest", "windows-2025"],
                None,
                None,
                &[],
            ),
            ("self-hosted Linux runner in upper case", &["SELF-HOSTED", "LINUX"], None, None, &[]),
            ("self-hosted macOS runner", &["self-hosted", "macos", "arm64"], None, None, &[]),
            ("self-hosted runner with GH-hosted runner label", &["self-hosted", "ubuntu-24.04"], None, None, &[]),
            ("larger Ubuntu runner", &["ubuntu-latest-16-cores"], None, None, &[]),
            ("larger Ubuntu runner with other labels", &["ubuntu-latest", "ubuntu-latest-16-cores"], None, None, &[]),
            ("larger Windows runner", &["windows-latest-8-cores"], None, None, &[]),
            ("multiple labels for GH-hosted Linux runner", &["ubuntu-latest", "ubuntu-24.04"], None, None, &[]),
            ("multiple labels for GH-hosted Windows runner", &["windows-latest", "windows-2025"], None, None, &[]),
            ("windows-latest and windows-2025-vs2026", &["windows-latest", "windows-2025-vs2026"], None, None, &[]),
            ("windows-2025 and windows-2025-vs2026", &["windows-2025", "windows-2025-vs2026"], None, None, &[]),
            ("multiple labels for GH-hosted macOS runner", &["macos-latest", "macos-26"], None, None, &[]),
            ("macos-latest-large is macos-26-large", &["macos-latest-large", "macos-26-large"], None, None, &[]),
            ("macos-latest-xlarge is macos-26-xlarge", &["macos-latest-xlarge", "macos-26-xlarge"], None, None, &[]),
            ("ubuntu-latest in a rollout", &["ubuntu-latest", "ubuntu-26.04"], None, None, &[]),
            ("user-defined labels", &["self-hosted", "foo", "bar", "linux"], None, Some(&["foo", "bar"]), &[]),
            (
                "user-defined labels with patterns",
                &["self-hosted", "INSTANCE_TYPE=m6a.large", "some-base-prefix:size=large&cpu=8"],
                None,
                Some(&["INSTANCE_TYPE=*", "some-base-prefix:size=*&cpu=?"]),
                &[],
            ),
            ("escaped character in a pattern", &[r"linux-[arch]"], None, Some(&[r"*-\[*]"]), &[]),
            ("matrix", &["${{matrix.os}}"], Some(&["ubuntu-latest", "windows-latest"]), None, &[]),
            ("matrix at second label", &["self-hosted", "${{matrix.os}}"], Some(&["linux", "windows"]), None, &[]),
            ("matrix at first label", &["${{matrix.os}}", "ubuntu-24.04"], Some(&["ubuntu-latest"]), None, &[]),
            (
                "self-hosted is one value of the matrix",
                &["${{matrix.os}}"],
                Some(&["self-hosted", "ubntu-latest"]),
                None,
                &[r#""ubntu-latest" is unknown"#],
            ),
            (
                "user-defined label with matrix",
                &["self-hosted", "${{matrix.os}}"],
                Some(&["foo", "bar"]),
                Some(&["foo", "bar"]),
                &[],
            ),
            (
                "prefix and a matrix value",
                &["foo-${{matrix.os}}"],
                Some(&["ubuntu-latest"]),
                None,
                &[r#"label "foo-ubuntu-latest" is unknown"#],
            ),
            (
                "matrix value and a suffix",
                &["${{matrix.os}}-bar"],
                Some(&["ubuntu-latest"]),
                None,
                &[r#"label "ubuntu-latest-bar" is unknown"#],
            ),
            ("not a matrix", &["${{fromJSON(env.FOO).os}}"], Some(&["ubuntu-latest"]), None, &[]),
            ("not a matrix 2", &["${{env.os}}"], Some(&["ubuntu-latest"]), None, &[]),
            ("matrix object", &["${{matrix}}"], Some(&["ubuntu-latest"]), None, &[]),
            ("cannot parse expression", &["${{}}"], Some(&["ubuntu-latest"]), None, &[]),
            ("matrix value with expression", &["${{matrix.os}}"], Some(&["ubuntu-latest", "${{env.OS}}"]), None, &[]),
            ("no matrix", &["${{matrix.os}}"], None, None, &[]),
            ("ubuntu-26.04", &["ubuntu-26.04"], None, None, &[]),
            ("ubuntu-24.04", &["ubuntu-24.04"], None, None, &[]),
            ("ubuntu-22.04", &["ubuntu-22.04"], None, None, &[]),
            ("undefined label", &["linux-latest"], None, None, &[r#""linux-latest" is unknown"#]),
            ("custom label next to self-hosted", &["self-hosted", "foo"], None, None, &[]),
            ("custom label without self-hosted", &["ubuntu-latest", "foo"], None, None, &[r#""foo" is unknown"#]),
            ("larger runner of a known label", &["ubuntu-24.04-xl"], None, None, &[]),
            ("larger runner with a size in cores", &["ubuntu-latest-16-cores"], None, None, &[]),
            (
                "larger runner of an unknown base",
                &["ubuntu-99.04-xl"],
                None,
                None,
                &[r#""ubuntu-99.04-xl" is unknown"#],
            ),
            (
                "GH-hosted runner labels conflict",
                &["ubuntu-latest", "windows-latest"],
                None,
                None,
                &[r#"label "windows-latest" conflicts with label "ubuntu-latest""#],
            ),
            (
                "self-hosted runner labels conflict",
                &["self-hosted", "windows", "linux"],
                None,
                None,
                &[r#"label "linux" conflicts with label "windows""#],
            ),
            (
                "self-hosted labels conflict with GH-hosted label",
                &["self-hosted", "windows", "macOS-latest"],
                None,
                None,
                &[r#"label "macOS-latest" conflicts with label "windows""#],
            ),
            (
                "GH-hosted labels multiple conflicts",
                &["ubuntu-latest", "windows-latest", "macos-latest"],
                None,
                None,
                &[
                    r#"label "windows-latest" conflicts with label "ubuntu-latest""#,
                    r#"label "macos-latest" conflicts with label "ubuntu-latest""#,
                ],
            ),
            (
                "conflict mixed with self-hosted labels",
                &["self-hosted", "ubuntu-latest", "x64", "windows-latest", "foo"],
                None,
                Some(&["foo"]),
                &[r#"label "windows-latest" conflicts with label "ubuntu-latest""#],
            ),
            (
                "conflict ignore case",
                &["macOS-latest", "Windows-latest"],
                None,
                None,
                &[r#"label "Windows-latest" conflicts with label "macOS-latest""#],
            ),
            (
                "conflict with matrix at second label",
                &["ubuntu-latest", "${{matrix.os}}"],
                Some(&["windows-latest", "macos-latest"]),
                None,
                &[
                    r#"label "windows-latest" conflicts with label "ubuntu-latest""#,
                    r#"label "macos-latest" conflicts with label "ubuntu-latest""#,
                ],
            ),
            (
                "conflict with matrix at first label",
                &["${{matrix.os}}", "ubuntu-latest"],
                Some(&["windows-latest", "macos-latest"]),
                None,
                &[r#"label "ubuntu-latest" conflicts with label"#],
            ),
            (
                // Both labels have the same value in each job, unlike v2 which compares every pair of values
                "no conflict between the values of one matrix key",
                &["${{matrix.os}}", "${{matrix.OS}}"],
                Some(&["windows-latest", "macos-latest"]),
                None,
                &[],
            ),
            (
                "windows-latest is not 2022",
                &["windows-latest", "windows-2022"],
                None,
                None,
                &[r#"label "windows-2022" conflicts with label "windows-latest""#],
            ),
            (
                "windows-latest-8-cores is not 2022",
                &["windows-latest-8-cores", "windows-2022"],
                None,
                None,
                &[r#"label "windows-2022" conflicts with label "windows-latest-8-cores""#],
            ),
            (
                "macos-latest is not 15",
                &["macos-latest", "macos-15"],
                None,
                None,
                &[r#"label "macos-15" conflicts with label "macos-latest""#],
            ),
            (
                "macos-latest-large is not 15",
                &["macos-latest-large", "macos-15-large"],
                None,
                None,
                &[r#"label "macos-15-large" conflicts with label "macos-latest-large""#],
            ),
            (
                "macos-latest arm64 and large Intel",
                &["macos-latest", "macos-latest-large"],
                None,
                None,
                &[r#"label "macos-latest-large" conflicts with label "macos-latest""#],
            ),
            (
                "Linux version conflict",
                &["ubuntu-latest", "ubuntu-22.04"],
                None,
                None,
                &[r#"label "ubuntu-22.04" conflicts with label "ubuntu-latest""#],
            ),
            (
                "macOS version conflict",
                &["macos-14", "macos-15"],
                None,
                None,
                &[r#"label "macos-15" conflicts with label "macos-14""#],
            ),
            (
                "Windows version conflict",
                &["windows-2025", "windows-2022"],
                None,
                None,
                &[r#"label "windows-2022" conflicts with label "windows-2025""#],
            ),
            (
                "Linux 22 and 24",
                &["ubuntu-24.04", "ubuntu-22.04"],
                None,
                None,
                &[r#"label "ubuntu-22.04" conflicts with label "ubuntu-24.04""#],
            ),
            (
                "Linux 24 and 26",
                &["ubuntu-26.04", "ubuntu-24.04"],
                None,
                None,
                &[r#"label "ubuntu-24.04" conflicts with label "ubuntu-26.04""#],
            ),
            (
                "macOS architecture",
                &["macos-15", "macos-15-intel"],
                None,
                None,
                &[r#"label "macos-15-intel" conflicts with label "macos-15""#],
            ),
            (
                "macOS 26 architecture",
                &["macos-26", "macos-26-intel"],
                None,
                None,
                &[r#"label "macos-26-intel" conflicts with label "macos-26""#],
            ),
            (
                "Windows architecture",
                &["windows-2025", "windows-11-arm"],
                None,
                None,
                &[r#"label "windows-11-arm" conflicts with label "windows-2025""#],
            ),
            (
                "Windows 11 Arm images",
                &["windows-11-arm", "windows-11-vs2026-arm"],
                None,
                None,
                &[r#"label "windows-11-vs2026-arm" conflicts with label "windows-11-arm""#],
            ),
            (
                "macOS XL and normal",
                &["macos-26-xlarge", "macos-26"],
                None,
                None,
                &[r#"label "macos-26" conflicts with label "macos-26-xlarge""#],
            ),
            (
                "Xcode 27 sizes",
                &["xcode-27", "xcode-27-xlarge"],
                None,
                None,
                &[r#"label "xcode-27-xlarge" conflicts with label "xcode-27""#],
            ),
            (
                "Xcode 27 and macOS 26",
                &["xcode-27", "macos-26"],
                None,
                None,
                &[r#"label "macos-26" conflicts with label "xcode-27""#],
            ),
            (
                "larger runner labels conflict",
                &["ubuntu-latest-16-cores", "windows-latest-8-cores"],
                None,
                None,
                &[r#"label "windows-latest-8-cores" conflicts with label "ubuntu-latest-16-cores""#],
            ),
            (
                "invalid glob pattern",
                &["self-hosted", "INSTANCE_TYPE=m6a.large"],
                None,
                Some(&["INSTANCE_TYPE=["]),
                &[
                    r#"label pattern "INSTANCE_TYPE=[" is an invalid glob. kindly check list of labels in jactionlint.yaml config file: syntax error in pattern"#,
                ],
            ),
        ];
        for (what, labels, matrix, known, errs) in cases {
            check(what, run(labels, *matrix, *known, false), errs);
        }
    }

    #[test]
    fn include_values_replaced_in_every_job() {
        let job = |runs_on: &str, matrix: &str| {
            format!(
                "on: push\njobs:\n  a:\n    runs-on: {runs_on}\n    strategy:\n      matrix:\n{matrix}    steps:\n      - run: echo\n"
            )
        };
        // The one job has `version: latest`: the second entry replaces what the first added
        let replaced =
            "        os: [ubuntu]\n        include:\n          - version: wrong\n          - version: latest\n";
        let kept = "        os: [a, b]\n        include:\n          - version: wrong\n          - os: a\n            version: latest\n";
        for (what, src, want) in [
            ("concatenated", job("ubuntu-${{ matrix.version }}", replaced), &[][..]),
            (
                "whole label",
                job(
                    "${{ matrix.version }}",
                    &replaced.replace(": wrong", ": wrong-label").replace(": latest", ": ubuntu-latest"),
                ),
                &[],
            ),
            (
                "kept in the job of b",
                job("ubuntu-${{ matrix.version }}", kept),
                &[r#"label "ubuntu-wrong" is unknown"#][..],
            ),
            (
                // '1' is a string, which may not match the number 1, so the first entry may be a job of its own
                "kept in the job of a string that may not match a number",
                job(
                    "${{ matrix.runner }}",
                    "        n: [1]\n        include:\n          - n: '1'\n            runner: wrong-label\n          - runner: ubuntu-latest\n",
                ),
                &[r#"label "wrong-label" is unknown"#][..],
            ),
        ] {
            let have: Vec<String> = lint_with(&[&FACTORY], None, Some(test_day("2026-10-13")), &src)
                .into_iter()
                .map(|e| e.message)
                .collect();
            check(what, have, want);
        }
    }

    #[test]
    fn conflicts_within_one_matrix_job() {
        let job = |runs_on: &str, matrix: &str| {
            format!(
                "on: push\njobs:\n  a:\n    runs-on: {runs_on}\n    strategy:\n      matrix:\n{matrix}    steps:\n      - run: echo\n"
            )
        };
        let os = "        os: [windows-latest, macos-latest]\n";
        for (what, src, want) in [
            ("one key twice", job("['${{ matrix.os }}', '${{ matrix.OS }}']", os), &[][..]),
            (
                "two keys",
                job("['${{ matrix.os }}', '${{ matrix.other }}']", &format!("{os}        other: [ubuntu-latest]\n")),
                &[r#"label "ubuntu-latest" conflicts with label "windows-latest""#][..],
            ),
            (
                "two labels of the same value",
                job("['${{ matrix.os }}-latest', '${{ matrix.os }}-2022']", "        os: [windows]\n"),
                &[r#"label "windows-2022" conflicts with label "windows-latest""#][..],
            ),
        ] {
            let have: Vec<String> = lint_with(&[&FACTORY], None, Some(test_day("2026-10-13")), &src)
                .into_iter()
                .map(|e| e.message)
                .collect();
            check(what, have, want);
        }
    }

    #[test]
    fn do_nothing_on_no_runs_on() {
        let mut rule = RuleRunnerLabel::new();
        rule.visit_job_pre(&Job::default()).unwrap();
        assert!(rule.base.errs().is_empty());
    }

    #[test]
    fn all_github_hosted_runner_labels() {
        let mut all: Vec<&str> = github_hosted_runner_labels().to_vec();
        all.extend(self_hosted_runner_preset_os_labels());
        assert_eq!(all.len(), jactionlint_data::runner_labels::default_runner_os_compats().len());
        for l in all {
            assert_eq!(l, go_to_lower(l));
            assert!(default_runner_os_compat(l).is_some(), "{l}");
        }
    }

    #[test]
    fn strict_labels() {
        type Case<'a> = (&'a str, &'a [&'a str], Option<&'a [&'a str]>, &'a [&'a str]);
        let cases: &[Case] = &[
            ("listed label only", &["my-runner"], Some(&["my-runner"]), &[]),
            ("glob in known labels", &["gpu-a100"], Some(&["gpu-*"]), &[]),
            (
                "GitHub-hosted label is rejected",
                &["ubuntu-latest"],
                Some(&["my-runner"]),
                &[r#"label "ubuntu-latest" is not allowed"#],
            ),
            (
                "default self-hosted label is rejected",
                &["self-hosted", "my-runner"],
                Some(&["my-runner"]),
                &[r#"label "self-hosted" is not allowed"#],
            ),
            ("default label listed", &["self-hosted", "my-runner"], Some(&["self-hosted", "my-runner"]), &[]),
            ("no known labels", &["ubuntu-latest"], None, &[r#"label "ubuntu-latest" is not allowed"#]),
            (
                "conflict of listed built-in labels",
                &["ubuntu-latest", "windows-latest"],
                Some(&["ubuntu-latest", "windows-latest"]),
                &[r#"label "windows-latest" conflicts with label "ubuntu-latest""#],
            ),
            ("invalid glob", &["x"], Some(&["["]), &[r#"label pattern "[" is an invalid glob"#]),
        ];
        for (what, labels, known, errs) in cases {
            check(what, run(labels, None, *known, true), errs);
        }
    }

    #[test]
    fn retired_runner_label_is_unknown() {
        let runs_on = |v: &str| format!("on: push\njobs:\n  j:\n    runs-on: {v}\n    steps:\n      - run: echo\n");
        let lint = |day: &str, cfg: &str, src: &str| -> Vec<jactionlint_core::Error> {
            lint_with(&[&FACTORY], test_config(cfg), Some(test_day(day)), src)
        };
        let cases: &[(&str, &str, &str)] = &[
            ("2026-11-01", "macos-14", ""),
            (
                "2026-11-02",
                "macos-14",
                r#"label "macos-14" is unknown. GitHub retired it on 2026-11-02, so a job on it never gets a runner. use "macos-15" or "macos-26" instead (https://github.com/actions/runner-images/issues/13518)"#,
            ),
            ("2027-01-01", "macos-14-large", r#"use "macos-15-large" or "macos-26-large""#),
            ("2027-04-16", "ubuntu-22.04", ""),
            ("2027-04-17", "ubuntu-22.04", "GitHub retired it on 2027-04-17"),
            (
                "2026-10-13",
                "macos-13",
                r#"label "macos-13" is unknown. GitHub retired it on 2025-12-04, so a job on it never gets a runner. use "macos-15" or "macos-26" instead"#,
            ),
            ("2026-10-13", "ubuntu-20.04", "GitHub retired it on 2025-04-15"),
            ("2026-10-13", "windows-2019", r#"use "windows-2022" or "windows-2025" instead"#),
            ("2026-10-13", "macos-27", "available labels are"),
        ];
        for (day, label, want) in cases {
            let got: Vec<String> = lint(day, "profile: correctness\n", &runs_on(label))
                .into_iter()
                .filter(|e| e.id == "unknown-runner-label")
                .map(|e| e.message)
                .collect();
            if want.is_empty() {
                assert!(got.is_empty(), "{day} {label}: {got:?}");
                continue;
            }
            assert!(got.len() == 1 && got[0].contains(want), "{day} {label}: want {want:?} in {got:?}");
            if *want != "available labels are" {
                assert!(!got[0].contains("available labels are"), "{got:?}");
            }
        }

        let got = lint("2026-12-01", "profile: correctness\n", &runs_on("macos-27"));
        assert!(got.len() == 1 && !got[0].message.contains("\"macos-14\"") && got[0].message.contains("\"macos-15\""));
        assert!(lint("2027-01-01", "profile: correctness\n", &runs_on("[self-hosted, macos-14]")).is_empty());
        assert!(lint("2027-01-01", "profile: correctness\n", &runs_on("[self-hosted, macos-13]")).is_empty());
        let cfg = "profile: correctness\nself-hosted-runner:\n  labels: [macos-13]\n";
        assert!(lint("2026-10-13", cfg, &runs_on("macos-13")).is_empty());
        for e in lint("2027-01-01", "profile: correctness\n", &runs_on("[macos-14, windows-2025]")) {
            assert_ne!(e.id, "conflicting-runner-labels", "{e:?}");
        }
    }

    #[test]
    fn path_match_like_go() {
        let cases: &[(&str, &str, Result<bool, ()>)] = &[
            ("abc", "abc", Ok(true)),
            ("*", "abc", Ok(true)),
            ("*c", "abc", Ok(true)),
            ("a*", "a", Ok(true)),
            ("a*", "abc", Ok(true)),
            ("a*", "ab/c", Ok(false)),
            ("a*/b", "abc/b", Ok(true)),
            ("a*/b", "a/c/b", Ok(false)),
            ("a*b*c*d*e*/f", "axbxcxdxe/f", Ok(true)),
            ("a*b*c*d*e*/f", "axbxcxdxexxx/f", Ok(true)),
            ("a*b*c*d*e*/f", "axbxcxdxe/xxx/f", Ok(false)),
            ("a*b*c*d*e*/f", "axbxcxdxexxx/fff", Ok(false)),
            ("a*b?c*x", "abxbbxdbxebxczzx", Ok(true)),
            ("a*b?c*x", "abxbbxdbxebxczzy", Ok(false)),
            ("ab[c]", "abc", Ok(true)),
            ("ab[b-d]", "abc", Ok(true)),
            ("ab[e-g]", "abc", Ok(false)),
            ("ab[^c]", "abc", Ok(false)),
            ("ab[^b-d]", "abc", Ok(false)),
            ("ab[^e-g]", "abc", Ok(true)),
            ("a\\*b", "a*b", Ok(true)),
            ("a\\*b", "ab", Ok(false)),
            ("a?b", "a☺b", Ok(true)),
            ("a[^a]b", "a☺b", Ok(true)),
            ("a???b", "a☺b", Ok(false)),
            ("a[^a][^a][^a]b", "a☺b", Ok(false)),
            ("[a-ζ]*", "α", Ok(true)),
            ("*[a-ζ]", "A", Ok(false)),
            ("a?b", "a/b", Ok(false)),
            ("a*b", "a/b", Ok(false)),
            ("[\\]a]", "]", Ok(true)),
            ("[\\-]", "-", Ok(true)),
            ("[x\\-]", "x", Ok(true)),
            ("[x\\-]", "-", Ok(true)),
            ("[x\\-]", "z", Ok(false)),
            ("[\\-x]", "x", Ok(true)),
            ("[\\-x]", "-", Ok(true)),
            ("[\\-x]", "a", Ok(false)),
            ("[]a]", "]", Err(())),
            ("[-]", "-", Err(())),
            ("[x-]", "x", Err(())),
            ("[x-]", "-", Err(())),
            ("[x-]", "z", Err(())),
            ("[-x]", "x", Err(())),
            ("[-x]", "-", Err(())),
            ("[-x]", "a", Err(())),
            ("\\", "a", Err(())),
            ("[a-b-c]", "a", Err(())),
            ("[", "a", Err(())),
            ("[^", "a", Err(())),
            ("[^bc", "a", Err(())),
            ("a[", "a", Err(())),
            ("a[", "ab", Err(())),
            ("a[", "x", Err(())),
            ("a/b[", "x", Err(())),
            ("*x", "xxx", Ok(true)),
        ];
        for (p, s, want) in cases {
            assert_eq!(path_match(p, s), *want, "Match({p:?}, {s:?})");
        }
    }
}
