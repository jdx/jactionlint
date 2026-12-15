//! The parser of the metadata files of actions (action.yml), as `ParseAction` in action_file.go. It reads the metadata
//! into an `ActionFile` with the parser of workflows, so that the steps of a composite action are the same syntax
//! tree as the steps of a workflow job.

use indexmap::IndexMap;

use crate::ast::*;
use crate::gopath;
use crate::parse::{Parser, SYNTAX_CHECK_KIND};
use jactionlint_core::Error;
use jactionlint_core::gofmt::{go_quote, go_to_lower};
use jactionlint_yaml::{self as yaml, Node};

/// The ID of the syntax errors of action.yml files (`actionSyntaxID`).
pub const ACTION_SYNTAX_ID: &str = "action-syntax";

/// The ID of the synthetic job which holds the steps of a composite action.
pub const COMPOSITE_JOB_ID: &str = "composite-action";

/// The names GitHub reads the metadata of an action from (`actionFileNames`).
pub const ACTION_FILE_NAMES: [&str; 2] = ["action.yml", "action.yaml"];

/// Parses the content of an action metadata file (action.yml). It returns all errors detected while parsing the
/// input. Like `parse`, detecting one error does not stop parsing. The returned workflow is `None` only when the input
/// is not valid YAML; the error of the YAML parser is then the only error.
pub fn parse_action(src: &str) -> (Option<Workflow>, Vec<Error>) {
    let doc = match yaml::load(src) {
        Ok(d) => d,
        Err(e) => {
            let m = format!("could not parse as YAML: {}", e.message);
            return (None, vec![Error::new(SYNTAX_CHECK_KIND, "yaml-syntax", e.line, e.column, m)]);
        }
    };
    let mut p = Parser::new(src, yaml::source_lines(src), ACTION_SYNTAX_ID);
    let mut w = p.parse_action(&doc);
    w.comments = crate::comments::CommentIndex::new(src);
    w.source = src.to_string();
    (Some(w), p.errors)
}

/// Whether the runtime is the one of a JavaScript action (`nodeUsingRegex`, `^node[0-9]+$`). Versions are not
/// enumerated because GitHub adds a new one every few years.
fn is_node_using(using: &str) -> bool {
    using.strip_prefix("node").is_some_and(|v| !v.is_empty() && v.bytes().all(|c| c.is_ascii_digit()))
}

impl Parser<'_> {
    fn parse_action(&mut self, doc: &yaml::Document) -> Workflow {
        self.resolve_aliases(doc);

        let mut a = ActionFile { pos: Pos::new(1, 1), ..Default::default() };
        let mut w = Workflow { jobs: Some(IndexMap::new()), ..Default::default() };

        let n = &doc.root;
        let Some(root) = n.content.first() else {
            let pos = Pos::new(n.line.max(1), n.column.max(1));
            self.error_id_at(ACTION_SYNTAX_ID, pos, "action metadata is empty");
            w.action = Some(a);
            return w;
        };

        self.parse_section_mapping("action", root, false, true, |p, e| {
            let (k, v) = (e.key, &e.val);
            match e.id.as_str() {
                "name" => a.name = Some(p.parse_string(v, true)),
                "author" => a.author = Some(p.parse_string(v, true)),
                "description" => a.description = Some(p.parse_string(v, true)),
                "inputs" => a.inputs = p.parse_action_inputs(v),
                "outputs" => a.outputs = p.parse_action_outputs(v),
                "runs" => a.runs = Some(p.parse_action_runs(k.pos, v)),
                "branding" => {} // Only decorates the Marketplace page.
                _ => p.unexpected_key(
                    &k,
                    "action",
                    &["name", "author", "description", "inputs", "outputs", "runs", "branding"],
                ),
            }
        });

        let Some(runs) = &a.runs else {
            self.error(root, "\"runs\" section is missing in action metadata");
            w.action = Some(a);
            return w;
        };

        if runs.is_composite()
            && let Some(steps) = &runs.steps
        {
            let job = Job {
                id: Str { value: COMPOSITE_JOB_ID.to_string(), pos: runs.pos, ..Default::default() },
                steps: Some(steps.clone()),
                pos: runs.pos,
                composite: true,
                ..Default::default()
            };
            w.jobs.get_or_insert_default().insert(COMPOSITE_JOB_ID.to_string(), job);
        }
        w.action = Some(a);
        w
    }

    fn parse_action_inputs(&mut self, n: &Node) -> Vec<ActionFileInput> {
        let mut ret = Vec::new();
        self.parse_section_mapping("inputs", n, false, false, |p, e| {
            let mut input = ActionFileInput { id: e.key, ..Default::default() };
            let where_ = format!("input {}", go_quote(&input.id.value));
            p.parse_mapping(&where_, &e.val, true, true, |p, f| match f.id.as_str() {
                "description" => input.description = Some(p.parse_string(&f.val, true)),
                "required" => input.required = p.parse_bool(&f.val),
                "default" => input.default = Some(p.parse_string(&f.val, true)),
                "deprecationMessage" => input.deprecation_message = Some(p.parse_string(&f.val, true)),
                "type" | "options" => {
                    // Copied from workflow_dispatch, where inputs are typed. GitHub ignores them for actions.
                    let m = format!(
                        "{} has no effect on the input {} of an action, whose inputs are always strings. remove it or document the accepted values in \"description\"",
                        go_quote(&f.key.value),
                        go_quote(&input.id.value)
                    );
                    p.error_at(f.key.pos, m);
                }
                _ => p.unexpected_key(&f.key, &where_, &["description", "required", "default", "deprecationMessage"]),
            });
            ret.push(input);
        });
        ret
    }

    fn parse_action_outputs(&mut self, n: &Node) -> Vec<ActionFileOutput> {
        let mut ret = Vec::new();
        self.parse_section_mapping("outputs", n, false, false, |p, e| {
            let mut out = ActionFileOutput { id: e.key, ..Default::default() };
            let where_ = format!("output {}", go_quote(&out.id.value));
            p.parse_mapping(&where_, &e.val, true, true, |p, f| match f.id.as_str() {
                "description" => out.description = Some(p.parse_string(&f.val, true)),
                "value" => out.value = Some(p.parse_string(&f.val, false)),
                _ => p.unexpected_key(&f.key, &where_, &["description", "value"]),
            });
            ret.push(out);
        });
        ret
    }

    fn parse_action_runs(&mut self, pos: Pos, n: &Node) -> ActionFileRuns {
        let mut r = ActionFileRuns { pos, ..Default::default() };
        let mut steps_key: Option<Str> = None;
        let mut other_keys: Vec<Str> = Vec::new();
        self.parse_section_mapping("runs", n, false, true, |p, e| {
            let (k, v) = (e.key, &e.val);
            match e.id.as_str() {
                "using" => r.using = Some(p.parse_string(v, false)),
                "steps" => {
                    steps_key = Some(k);
                    r.steps = p.parse_steps("steps", v);
                }
                "main" => {
                    other_keys.push(k);
                    r.main = Some(p.parse_string(v, false));
                }
                "image" => {
                    other_keys.push(k);
                    r.image = Some(p.parse_string(v, false));
                }
                "pre-if" => {
                    other_keys.push(k);
                    r.pre_if = Some(p.parse_string(v, false));
                }
                "post-if" => {
                    other_keys.push(k);
                    r.post_if = Some(p.parse_string(v, false));
                }
                "pre" | "post" | "args" | "entrypoint" | "pre-entrypoint" | "post-entrypoint" | "env" => {
                    other_keys.push(k)
                }
                _ => p.unexpected_key(
                    &k,
                    "runs",
                    &[
                        "using",
                        "steps",
                        "main",
                        "pre",
                        "pre-if",
                        "post",
                        "post-if",
                        "image",
                        "args",
                        "entrypoint",
                        "pre-entrypoint",
                        "post-entrypoint",
                        "env",
                    ],
                ),
            }
        });

        let Some(using) = &r.using else {
            self.error(
                n,
                "\"using\" is missing in \"runs\" section. it must be \"composite\", \"docker\" or a Node.js runtime such as \"node24\"",
            );
            return r;
        };
        if using.value.is_empty() {
            return r; // reported as an empty string
        }
        let lower = go_to_lower(&using.value);
        if lower == "composite" {
            if steps_key.is_none() {
                self.error_at(using.pos, "\"steps\" is missing in \"runs\" section of the composite action");
            }
            for k in &other_keys {
                let m = format!(
                    "{} is not available in \"runs\" section of the composite action. it is for JavaScript and Docker actions",
                    go_quote(&k.value)
                );
                self.error_at(k.pos, m);
            }
            let steps = r.steps.as_deref().unwrap_or_default();
            self.check_composite_shells(steps);
            self.check_composite_step_keys(steps);
        } else if lower == "docker" {
            if r.image.is_none() {
                self.error_at(using.pos, "\"image\" is missing in \"runs\" section of the Docker action");
            }
            if let Some(k) = &steps_key {
                self.error_at(k.pos, "\"steps\" is only available in the composite action but \"using\" is \"docker\"");
            }
        } else if is_node_using(&lower) {
            if r.main.is_none() {
                self.error_at(using.pos, format!("\"main\" is missing in \"runs\" section of the {lower} action"));
            }
            if let Some(k) = &steps_key {
                let m = format!(
                    "\"steps\" is only available in the composite action but \"using\" is {}",
                    go_quote(&using.value)
                );
                self.error_at(k.pos, m);
            }
        } else {
            let m = format!(
                "\"using\" {} is invalid. it must be \"composite\", \"docker\" or a Node.js runtime such as \"node24\"",
                go_quote(&using.value)
            );
            self.error_at(using.pos, m);
        }
        r
    }

    /// Reports the "run" steps of a composite action which have no "shell". Unlike a workflow job, a composite action
    /// has no default shell, so GitHub rejects the action.
    fn check_composite_shells(&mut self, steps: &[Step]) {
        walk_steps(steps, &mut |s| {
            let Some(Exec::Run(run)) = &s.exec else { return };
            if run.shell.is_some() {
                return;
            }
            let pos = run.run_pos.unwrap_or(s.pos);
            self.error_at(
                pos,
                "\"shell\" is required for a \"run\" step of a composite action, which has no default shell. for example, add \"shell: bash\"",
            );
        });
    }

    /// Reports the keys of a step of a workflow which the steps of a composite action do not have. The runner reads the
    /// steps with the definitions "run-step" and "uses-step" of its action_yaml.json, which have no "timeout-minutes",
    /// so GitHub rejects the action.
    /// <https://github.com/actions/runner/blob/main/src/Runner.Worker/action_yaml.json>
    /// <https://docs.github.com/en/actions/reference/workflows-and-actions/metadata-syntax#runssteps>
    fn check_composite_step_keys(&mut self, steps: &[Step]) {
        walk_steps(steps, &mut |s| {
            if s.timeout_minutes.is_some()
                && let Some(k) = s.timeout_key
            {
                self.error_at(
                    k,
                    "\"timeout-minutes\" is not allowed in a step of a composite action. set it on the step that uses the action, or on the job, in the workflow",
                );
            }
        });
    }
}

/// Whether the path is the metadata file of an action (`IsActionPath`): a file named action.yml or action.yaml that
/// is not directly in ".github/workflows" (where every YAML file is a workflow). GitHub loads only the files directly
/// in that directory as workflows, so the file of a subdirectory is the action which a `uses:
/// ./.github/workflows/dir` refers to.
pub fn is_action_path(p: &str) -> bool {
    let p = p.replace('\\', "/");
    if !ACTION_FILE_NAMES.contains(&gopath::base(&p).as_str()) {
        return false;
    }
    !is_workflows_dir(&gopath::dir(&p))
}

/// Whether the slash-separated directory is ".github/workflows" (`isWorkflowsDir`).
pub fn is_workflows_dir(dir: &str) -> bool {
    let parts: Vec<&str> = dir.split('/').collect();
    let n = parts.len();
    n >= 2 && parts[n - 2] == ".github" && parts[n - 1] == "workflows"
}

#[cfg(test)]
mod tests;
