//! The port of rule_insecure_commands.go: workflows which opt in to the deprecated workflow commands `set-env` and
//! `add-path` by setting ACTIONS_ALLOW_UNSECURE_COMMANDS. Any process which can write to the output of a step can
//! then inject environment variables, which leads to code execution.
//! <https://github.blog/changelog/2020-10-01-github-actions-deprecating-set-env-and-add-path-commands/>

use jactionlint_core::gofmt::{go_equal_fold, go_to_lower};
use jactionlint_core::{Fix, NoFix, NoFixCode, TextEdit};
use jactionlint_workflow::ast::{Env, EnvVar, Job, Step, Workflow, go_space};

use crate::pass::{Pass, VisitResult};
use crate::rule::{ActionScope, Rule, RuleBase, RuleFactory};
use crate::support::helpers::rule_enabled;
use crate::support::scan::line_starts;
use crate::support::sites::src_line_end;

/// `insecureCommandsEnvVar`.
const INSECURE_COMMANDS_ENV_VAR: &str = "ACTIONS_ALLOW_UNSECURE_COMMANDS";

/// `RuleInsecureCommands`.
pub struct RuleInsecureCommands {
    base: RuleBase,
    src: Vec<u8>,
    /// The starts of the lines of `src`, built when a fix needs them.
    lines: Option<Vec<usize>>,
}

impl RuleInsecureCommands {
    /// `NewRuleInsecureCommands`. The source is used to put a fix on the errors. It can be empty.
    pub fn new(src: &[u8]) -> RuleInsecureCommands {
        RuleInsecureCommands {
            base: RuleBase::new("insecure-commands", "Checks that ACTIONS_ALLOW_UNSECURE_COMMANDS is not enabled"),
            src: src.to_vec(),
            lines: None,
        }
    }

    /// `lineIndex().startOf`: the offset of the start of the line, `None` when there is no such line.
    fn start_of(&mut self, line: usize) -> Option<usize> {
        let starts = self.lines.get_or_insert_with(|| line_starts(&self.src));
        if line < 1 || line > starts.len() {
            return None;
        }
        Some(starts[line - 1])
    }

    /// `fix`: removes the variable from the source. The mapping "env:" is removed too when the variable is its only
    /// entry. The fix is unsafe because a step which relies on the commands stops working. No fix is made unless the
    /// entry is a single line of a block mapping.
    fn fix(&mut self, env: &Env, v: &EnvVar) -> Option<Fix> {
        if self.src.is_empty() || v.name.pos.line == 0 {
            return None;
        }
        let mut start = self.start_of(v.name.pos.line)?;
        let src = &self.src;
        let line_end = src_line_end(src, start);
        let line = &src[start..line_end];
        let indent = leading_spaces(line);
        if indent == 0 || !is_key_line(&line[indent..], &v.name.value) {
            return None;
        }
        // The entry must end on this line: the next non-blank line is not more indented
        let mut next = next_line_start(src, line_end);
        while let Some(n) = next {
            let ne = src_line_end(src, n);
            let mut nl = &src[n..ne];
            while let [rest @ .., b' ' | b'\t'] = nl {
                nl = rest;
            }
            if nl.is_empty() {
                next = next_line_start(src, ne);
                continue;
            }
            if leading_spaces(nl) > indent {
                return None;
            }
            break;
        }
        let end = next_line_start(src, line_end).unwrap_or(src.len());

        if env.vars.as_ref().is_some_and(|vs| vs.len() == 1) {
            // Remove the "env:" line as well, which must be the line just above
            if v.name.pos.line < 2 {
                return None;
            }
            let ps = self.start_of(v.name.pos.line - 1)?;
            let src = &self.src;
            let pe = src_line_end(src, ps);
            let pl = &src[ps..pe];
            let pi = leading_spaces(pl);
            let text = String::from_utf8_lossy(pl);
            let mut trimmed = text.trim_matches(go_space);
            if let Some(c) = trimmed.find(" #") {
                trimmed = trimmed[..c].trim_matches(go_space);
            }
            if pi >= indent || trimmed != "env:" {
                return None;
            }
            start = ps;
        }
        Some(Fix {
            description: format!("Remove {INSECURE_COMMANDS_ENV_VAR}"),
            unsafe_: true,
            edits: vec![TextEdit { start, end, new_text: String::new() }],
        })
    }

    fn check_env(&mut self, env: Option<&Env>, place: &str) {
        let Some(env) = env else { return };
        let Some(v) = env.vars.as_ref().and_then(|vs| vs.get(&go_to_lower(INSECURE_COMMANDS_ENV_VAR))).cloned() else {
            return;
        };
        if !is_truthy_env_value(&v.value.value) {
            return;
        }
        let msg = format!(
            "the {place} enables the deprecated insecure workflow commands \"set-env\" and \"add-path\" with {INSECURE_COMMANDS_ENV_VAR}. any output of a step can inject environment variables with them. remove the variable and write to the files $GITHUB_ENV and $GITHUB_PATH instead"
        );
        let pos = v.name.pos;
        if let Some(fix) = self.fix(env, &v) {
            self.base.report_with_fix("insecure-commands", pos, msg, Some(fix));
            return;
        }
        self.base.report_id("insecure-commands", pos, msg);
        self.base.no_fix_last(NoFix {
            code: NoFixCode::UnsupportedShape,
            reason: "the variable is not a single-line entry of a block mapping that the fix can remove exactly, remove it by hand"
                .to_string(),
            option: String::new(),
        });
    }
}

/// The number of spaces at the start of the line.
fn leading_spaces(line: &[u8]) -> usize {
    line.iter().take_while(|&&b| b == b' ').count()
}

/// `isKeyLine`: the text is a block mapping entry "key: value" of the key.
fn is_key_line(text: &[u8], key: &str) -> bool {
    for q in ["", "\"", "'"] {
        let k = format!("{q}{key}{q}");
        if let Some(rest) = text.strip_prefix(k.as_bytes()) {
            return rest.iter().find(|&&b| b != b' ') == Some(&b':');
        }
    }
    false
}

/// `nextLineStart`: the offset of the line after the one which ends at `line_end`, `None` if there is none.
fn next_line_start(src: &[u8], line_end: usize) -> Option<usize> {
    let i = src[line_end..].iter().position(|&b| b == b'\n')?;
    let n = line_end + i + 1;
    (n < src.len()).then_some(n)
}

/// `isTruthyEnvValue`: the runner reads the value as true. It parses the variable as a boolean, which accepts "true"
/// in any case and nothing else ("1" does not enable the commands).
fn is_truthy_env_value(s: &str) -> bool {
    go_equal_fold(s.trim_matches(go_space), "true")
}

impl Pass for RuleInsecureCommands {
    fn visit_workflow_pre(&mut self, n: &Workflow) -> VisitResult {
        self.check_env(n.env.as_ref(), "workflow");
        Ok(())
    }

    fn visit_job_pre(&mut self, n: &Job) -> VisitResult {
        self.check_env(n.env.as_ref(), "job");
        Ok(())
    }

    fn visit_step(&mut self, n: &Step) -> VisitResult {
        self.check_env(n.env.as_ref(), "step");
        Ok(())
    }
}

impl Rule for RuleInsecureCommands {
    fn base(&self) -> &RuleBase {
        &self.base
    }
    fn base_mut(&mut self) -> &mut RuleBase {
        &mut self.base
    }
}

/// The factory of the rule, which `rule::PORTED` lists.
pub static FACTORY: RuleFactory = RuleFactory {
    name: "insecure-commands",
    ids: &["insecure-commands"],
    action: ActionScope::Applies,
    action_except: &[],
    new: |env| {
        if !rule_enabled(env.config.as_deref(), "insecure-commands") {
            return vec![];
        }
        vec![Box::new(RuleInsecureCommands::new(env.src))]
    },
};

#[cfg(test)]
mod tests {
    use super::*;
    use crate::support::testing::{lines, lint};

    /// `TestInsecureCommands`, with the fixes applied by the engine of jactionlint-fix.
    #[test]
    fn insecure_commands() {
        use jactionlint_fix::engine::{FixMode, apply_fixes};
        let cfg = "rules:\n  insecure-commands: error\n";
        let step = |env: &str| {
            format!("on: push\njobs:\n  a:\n    runs-on: ubuntu-latest\n    steps:\n      - run: echo\n{env}")
        };
        // the source after --fix=unsafe, empty when there is no fix
        let tests: Vec<(&str, String, &[usize], String)> = vec![
            ("true", step("        env:\n          ACTIONS_ALLOW_UNSECURE_COMMANDS: true\n"), &[8], step("")),
            (
                "1 does not enable the commands",
                step("        env:\n          ACTIONS_ALLOW_UNSECURE_COMMANDS: '1'\n"),
                &[],
                String::new(),
            ),
            ("lower case name and True", step("        env:\n          actions_allow_unsecure_commands: TRUE\n"), &[8], step("")),
            ("false", step("        env:\n          ACTIONS_ALLOW_UNSECURE_COMMANDS: false\n"), &[], String::new()),
            (
                "an expression is unknown",
                step("        env:\n          ACTIONS_ALLOW_UNSECURE_COMMANDS: ${{ inputs.x }}\n"),
                &[],
                String::new(),
            ),
            (
                "one of several entries",
                step("        env:\n          A: a\n          ACTIONS_ALLOW_UNSECURE_COMMANDS: true # opt in\n          B: b\n"),
                &[9],
                step("        env:\n          A: a\n          B: b\n"),
            ),
            (
                "workflow and job",
                "on: push\nenv:\n  ACTIONS_ALLOW_UNSECURE_COMMANDS: true\njobs:\n  a:\n    env:\n      ACTIONS_ALLOW_UNSECURE_COMMANDS: true\n      K: v\n    runs-on: ubuntu-latest\n    steps:\n      - run: echo\n".to_string(),
                &[3, 7],
                "on: push\njobs:\n  a:\n    env:\n      K: v\n    runs-on: ubuntu-latest\n    steps:\n      - run: echo\n".to_string(),
            ),
            ("flow mapping has no fix", step("        env: {ACTIONS_ALLOW_UNSECURE_COMMANDS: true}\n"), &[7], String::new()),
            (
                "quoted key",
                step("        env:\n          \"ACTIONS_ALLOW_UNSECURE_COMMANDS\": true\n          K: v\n"),
                &[8],
                step("        env:\n          K: v\n"),
            ),
        ];
        for (what, src, want, fixed) in tests {
            let errs = lint(&FACTORY, &src, Some(cfg));
            assert_eq!(lines(&errs, "insecure-commands"), want, "{what}");
            if fixed.is_empty() {
                for e in &errs {
                    assert!(e.fix.is_none(), "{what}: unexpected fix: {:?}", e.fix);
                    assert_eq!(e.no_fix.as_ref().unwrap().code, NoFixCode::UnsupportedShape, "{what}");
                }
                continue;
            }
            for e in &errs {
                let f = e.fix.as_ref().unwrap();
                assert!(f.unsafe_ && f.description == "Remove ACTIONS_ALLOW_UNSECURE_COMMANDS", "{what}: {f:?}");
            }
            let (got, n) = apply_fixes(src.as_bytes(), &errs, FixMode::Safe);
            assert!(n == 0 && got == src.as_bytes(), "{what}: the safe mode must not apply the fix");
            let (got, _) = apply_fixes(src.as_bytes(), &errs, FixMode::Unsafe);
            let got = String::from_utf8(got).unwrap();
            assert_eq!(got, fixed, "{what}");
            assert!(lint(&FACTORY, &got, Some(cfg)).is_empty(), "{what}: the fixed source is not clean");
        }
    }

    #[test]
    fn message() {
        let src = "on: push\njobs:\n  a:\n    runs-on: ubuntu-latest\n    env:\n      ACTIONS_ALLOW_UNSECURE_COMMANDS: ' True '\n    steps:\n      - run: echo\n";
        let errs = lint(&FACTORY, src, None);
        let got: Vec<String> = errs.iter().map(|e| format!("{}:{}: {}", e.line, e.column, e.message)).collect();
        assert_eq!(
            got,
            [
                "6:7: the job enables the deprecated insecure workflow commands \"set-env\" and \"add-path\" with ACTIONS_ALLOW_UNSECURE_COMMANDS. any output of a step can inject environment variables with them. remove the variable and write to the files $GITHUB_ENV and $GITHUB_PATH instead"
            ]
        );
    }
}
