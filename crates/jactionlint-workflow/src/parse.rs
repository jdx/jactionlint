//! The parser of workflow files, as `Parse` in parse.go. It reads the YAML node tree of src/yaml.rs into the syntax
//! tree of src/ast.rs and reports the syntax errors of the workflow with the messages of the Go implementation.
//!
//! The parser does not stop at the first error: it reports every error it finds and returns the tree of what it
//! could read.

use std::collections::HashMap;
use std::sync::Arc;

use indexmap::IndexMap;

use crate::ast::*;
use crate::comments::CommentIndex;
use crate::scalar_map::ScalarSource;
use jactionlint_core::Error;
use jactionlint_core::gofmt::{go_atoi, go_format_float, go_parse_float, go_quote, go_to_lower};
use jactionlint_yaml::{self as yaml, Document, Kind, Node, NodeRef, Style};

/// The kind of the errors which the parser reports.
pub const SYNTAX_CHECK_KIND: &str = "syntax-check";

/// The ID of the entries of a mapping whose key is `${{ insert }}`.
pub const INSERT_DIRECTIVE_ID: &str = "${{ insert }}";

/// Parses the source of a workflow file. It returns the syntax tree and every error found. The tree is `None` when
/// the source is not valid YAML; the error of the YAML parser is then the only error.
pub fn parse(src: &str) -> (Option<Workflow>, Vec<Error>) {
    let doc = match yaml::load(src) {
        Ok(d) => d,
        Err(e) => {
            let m = format!("could not parse as YAML: {}", e.message);
            return (None, vec![Error::new(SYNTAX_CHECK_KIND, "yaml-syntax", e.line, e.column, m)]);
        }
    };
    let mut p = Parser::new(src, yaml::source_lines(src), "workflow-syntax");
    let mut w = p.parse(&doc);
    w.comments = CommentIndex::new(src);
    w.source = src.to_string();
    (Some(w), p.errors)
}

pub fn pos_at(n: &Node) -> Pos {
    Pos::new(n.line, n.column)
}

/// `sprintf` and `delayedSprintf` of parse.go with one `%q` argument. Like the Go version, an empty argument leaves
/// the format as it is, so that the section of an empty key is named `%q section`.
fn sprintf_q(format: &str, arg: &str) -> String {
    if arg.is_empty() { format.to_string() } else { format.replacen("%q", &go_quote(arg), 1) }
}

/// `sortedQuotes` in quotes.go: `"a", "b", "c"`.
fn sorted_quotes(ss: &[&str]) -> String {
    let mut v = ss.to_vec();
    v.sort_unstable();
    v.iter().map(|s| go_quote(s)).collect::<Vec<_>>().join(", ")
}

/// Whether the key is the `${{ insert }}` directive of the template language of GitHub Actions. The value of the
/// entry is a mapping, or an expression which evaluates to a mapping, whose entries are inserted into the mapping.
pub fn is_insert_directive(k: &Str) -> bool {
    let v = k.value.trim_matches(go_space);
    if !v.starts_with("${{") || !v.ends_with("}}") {
        return false;
    }
    v[3..v.len() - 2].trim_matches(go_space) == "insert"
}

/// A key and its value in a mapping.
pub struct Entry {
    /// The key, lowercased when the keys of the mapping are case insensitive.
    pub id: String,
    pub key: Str,
    pub val: NodeRef,
}

/// The parser of workflows (`parser` of parse.go). Its helpers are public for the parser of Dependabot
/// configurations in jactionlint-dependabot, which reads its files with the same messages (dependabot_parse.go).
pub struct Parser<'a> {
    pub errors: Vec<Error>,
    /// The lines of the source.
    lines: Vec<&'a str>,
    /// The ID of the syntax errors: "workflow-syntax", or "action-syntax" for the metadata of an action (`syntaxID`
    /// in parse.go).
    syntax_id: &'static str,
    /// Lets the strings map their offsets to positions (`scalars`).
    scalars: Arc<ScalarSource>,
}

impl<'a> Parser<'a> {
    /// `newParser`: `src` is the source whose lines are `lines`.
    pub fn new(src: &str, lines: Vec<&'a str>, syntax_id: &'static str) -> Parser<'a> {
        Parser { errors: Vec::new(), lines, syntax_id, scalars: Arc::new(ScalarSource::new(src)) }
    }

    pub fn error(&mut self, n: &Node, m: impl Into<String>) {
        self.error_id_at(self.syntax_id, pos_at(n), m);
    }

    pub fn error_at(&mut self, pos: Pos, m: impl Into<String>) {
        self.error_id_at(self.syntax_id, pos, m);
    }

    pub fn error_id_at(&mut self, id: &str, pos: Pos, m: impl Into<String>) {
        self.errors.push(Error::new(SYNTAX_CHECK_KIND, id, pos.line, pos.col, m));
    }

    fn new_string(&self, n: &Node) -> Str {
        let literal = n.style == Style::Literal;
        Str {
            value: n.value.clone(),
            quoted: n.style.is_quoted(),
            pos: pos_at(n),
            literal,
            indent: if literal { self.literal_indent(n) } else { 0 },
            src: Some(self.scalars.clone()),
        }
    }

    /// The indentation stripped from a literal block scalar, or 0 when it cannot be determined reliably (an
    /// explicit indentation indicator, ...). Like the Go version, it reads the column as a byte offset.
    fn literal_indent(&self, n: &Node) -> usize {
        if n.line < 1 || n.line > self.lines.len() {
            return 0;
        }
        // The header must be a block scalar header like `|`, `|-`, `|+`. A digit is an explicit indentation
        // indicator, which is relative to the parent node. Not supported.
        let hdr = self.lines[n.line - 1].as_bytes();
        if n.column < 1 || n.column > hdr.len() || hdr[n.column - 1] != b'|' {
            return 0;
        }
        for &c in &hdr[n.column..] {
            if (b'1'..=b'9').contains(&c) {
                return 0;
            }
            if c == b'#' || c == b' ' {
                break;
            }
        }
        for l in &self.lines[n.line..] {
            let l = l.as_bytes();
            let i = l.iter().take_while(|&&c| c == b' ').count();
            if i == l.len() || l[i] == b'\r' {
                continue; // blank line
            }
            return i;
        }
        0
    }

    /// Reports the recursive aliases and the unused anchors, like `resolveAliases` in parse.go. src/yaml.rs already
    /// replaced the other aliases by their nodes.
    pub fn resolve_aliases(&mut self, doc: &Document) {
        for a in &doc.recursive_aliases {
            let m = format!(
                "recursive alias {} is found. anchor was declared at line {}, column {}",
                go_quote(&a.anchor),
                a.anchor_line,
                a.anchor_column
            );
            self.error_id_at("recursive-alias", Pos::new(a.line, a.column), m);
        }
        for a in &doc.anchors {
            if !a.used {
                let m = format!("anchor {} is defined but not used", go_quote(&a.name));
                self.error_id_at("unused-anchor", Pos::new(a.line, a.column), m);
            }
        }
    }

    pub fn unexpected_key(&mut self, s: &Str, sec: &str, expected: &[&str]) {
        let sec = if sec.contains(' ') { sec.to_string() } else { format!("{} section", go_quote(sec)) };
        let m = match expected.len() {
            1 => format!("expected {} key for {} but got {}", go_quote(expected[0]), sec, go_quote(&s.value)),
            0 => format!("unexpected key {} for {}", go_quote(&s.value), sec),
            _ => format!(
                "unexpected key {} for {}. expected one of {}",
                go_quote(&s.value),
                sec,
                sorted_quotes(expected)
            ),
        };
        self.error_at(s.pos, m);
    }

    fn check_not_empty(&mut self, sec: &str, len: usize, n: &Node) -> bool {
        if len == 0 {
            self.error(n, format!("{} section should not be empty", go_quote(sec)));
            return false;
        }
        true
    }

    pub fn check_sequence(&mut self, sec: &str, n: &Node, allow_empty: bool) -> bool {
        if n.kind != Kind::Sequence {
            let m = format!(
                "{} section must be sequence node but got {} node with {} tag",
                go_quote(sec),
                n.kind.name(),
                go_quote(&n.tag)
            );
            self.error(n, m);
            return false;
        }
        allow_empty || self.check_not_empty(sec, n.content.len(), n)
    }

    fn check_string(&mut self, n: &Node, allow_empty: bool) -> bool {
        // The tag is not checked to be !!str: other scalars (like 42) are strings of their representation
        if n.kind != Kind::Scalar {
            let m = format!(
                "expected scalar node for string value but found {} node with {} tag",
                n.kind.name(),
                go_quote(&n.tag)
            );
            self.error(n, m);
            return false;
        }
        if !allow_empty && n.value.is_empty() {
            self.error(n, "string should not be empty");
            return false;
        }
        true
    }

    fn missing_expression(&mut self, n: &Node, expecting: &str) {
        self.error(n, format!("expecting a single ${{{{...}}}} expression or {expecting}, but found plain text node"));
    }

    fn parse_expression(&mut self, n: &Node, expecting: &str) -> Option<Str> {
        if !is_expr_assigned(&n.value) {
            self.missing_expression(n, expecting);
            return None;
        }
        Some(self.new_string(n))
    }

    fn may_parse_expression(&self, n: &Node) -> Option<Str> {
        if n.tag != "!!str" || !is_expr_assigned(&n.value) {
            return None;
        }
        Some(self.new_string(n))
    }

    pub fn parse_string(&mut self, n: &Node, allow_empty: bool) -> Str {
        if !self.check_string(n, allow_empty) {
            return Str { pos: pos_at(n), ..Default::default() };
        }
        self.new_string(n)
    }

    pub fn parse_string_sequence(
        &mut self,
        sec: &str,
        n: &Node,
        allow_empty: bool,
        allow_elem_empty: bool,
    ) -> Option<Vec<Str>> {
        if !self.check_sequence(sec, n, allow_empty) {
            return None;
        }
        Some(n.content.iter().map(|c| self.parse_string(c, allow_elem_empty)).collect())
    }

    pub fn parse_string_or_string_sequence(
        &mut self,
        sec: &str,
        n: &Node,
        allow_empty: bool,
        allow_elem_empty: bool,
    ) -> Option<Vec<Str>> {
        if n.kind == Kind::Scalar {
            if allow_empty && n.tag == "!!null" {
                return Some(Vec::new()); // In the case of 'foo:'
            }
            return Some(vec![self.parse_string(n, allow_elem_empty)]);
        }
        self.parse_string_sequence(sec, n, allow_empty, allow_elem_empty)
    }

    pub fn parse_bool(&mut self, n: &Node) -> Option<Bool> {
        if n.kind != Kind::Scalar || (n.tag != "!!bool" && n.tag != "!!str") {
            let m = format!("expected bool value but found {} node with {} tag", n.kind.name(), go_quote(&n.tag));
            self.error(n, m);
            return None;
        }
        if n.tag == "!!str" {
            let e = self.parse_expression(n, "boolean literal \"true\" or \"false\"");
            return Some(Bool { value: false, expression: e, pos: pos_at(n) });
        }
        Some(Bool { value: n.value.eq_ignore_ascii_case("true"), expression: None, pos: pos_at(n) })
    }

    pub fn parse_int(&mut self, n: &Node) -> Option<Int> {
        if n.kind != Kind::Scalar || (n.tag != "!!int" && n.tag != "!!str") {
            let m = format!(
                "expected scalar node for integer value but found {} node with {} tag",
                n.kind.name(),
                go_quote(&n.tag)
            );
            self.error(n, m);
            return None;
        }
        if n.tag == "!!str" {
            let e = self.parse_expression(n, "integer literal")?;
            return Some(Int { value: 0, expression: Some(e), pos: pos_at(n) });
        }
        match go_atoi(&n.value) {
            Ok(i) => Some(Int { value: i, expression: None, pos: pos_at(n) }),
            Err(err) => {
                self.error(n, format!("invalid integer value: {}: {}", go_quote(&n.value), err));
                None
            }
        }
    }

    fn parse_float(&mut self, n: &Node) -> Option<Float> {
        if n.kind != Kind::Scalar || (n.tag != "!!float" && n.tag != "!!int" && n.tag != "!!str") {
            let m = format!(
                "expected scalar node for float value but found {} node with {} tag",
                n.kind.name(),
                go_quote(&n.tag)
            );
            self.error(n, m);
            return None;
        }
        if n.tag == "!!str" {
            let e = self.parse_expression(n, "float number literal")?;
            return Some(Float { value: 0.0, expression: Some(e), pos: pos_at(n) });
        }
        match go_parse_float(&n.value) {
            Ok(f) if !f.is_nan() => Some(Float { value: f, expression: None, pos: pos_at(n) }),
            // The Go version dereferences a nil error for NaN (`!!float nan`) and panics
            Ok(_) => {
                self.error(n, format!("invalid float value: {}: NaN", go_quote(&n.value)));
                None
            }
            Err(err) => {
                self.error(n, format!("invalid float value: {}: {}", go_quote(&n.value), err));
                None
            }
        }
    }

    /// Calls `f` with each entry of the mapping, in the order of the source, like the iterator `parseMapping` in
    /// parse.go. It reports the merge keys and the duplicate keys, which it skips. `where_` names the mapping in the
    /// messages.
    pub fn parse_mapping(
        &mut self,
        where_: &str,
        n: &Node,
        allow_empty: bool,
        case_sensitive: bool,
        mut f: impl FnMut(&mut Self, Entry),
    ) {
        if n.kind == Kind::Scalar && n.tag == "!!null" {
            if !allow_empty {
                self.error(n, format!("{where_} should not be empty. please remove this section if it's unnecessary"));
            }
            return;
        }
        if n.kind != Kind::Mapping {
            self.error(n, format!("{where_} is {} node but mapping node is expected", n.kind.name()));
            return;
        }

        let mut keys: HashMap<String, Pos> = HashMap::with_capacity(n.content.len() / 2);
        let mut empty = true;
        for pair in n.content.as_chunks::<2>().0 {
            let k = self.parse_string(&pair[0], false);
            let val = pair[1].clone();

            if k.value == "<<" {
                self.error_id_at("merge-key", k.pos, "GitHub Actions does not support YAML merge key \"<<\"");
                continue;
            }

            if is_insert_directive(&k) {
                // `${{ insert }}` is not a name: a mapping can have it more than once
                f(self, Entry { id: INSERT_DIRECTIVE_ID.to_string(), key: k, val });
                empty = false;
                continue;
            }

            // Keys of mappings are sometimes case insensitive. For example, the following matrix is invalid.
            //   matrix:
            //     foo: [1, 2, 3]
            //     FOO: [1, 2, 3]
            // To detect case insensitive duplicate keys, lowercase keys are compared
            let id = if case_sensitive { k.value.clone() } else { go_to_lower(&k.value) };

            if let Some(pos) = keys.get(&id) {
                let note = if case_sensitive { "" } else { ". note that this key is case insensitive" };
                let m = format!(
                    "key {} is duplicated in {}. previously defined at {}{}",
                    go_quote(&k.value),
                    where_,
                    pos,
                    note
                );
                self.error_id_at("duplicate-key", k.pos, m);
                continue;
            }

            let pos = k.pos;
            f(self, Entry { id: id.clone(), key: k, val });
            keys.insert(id, pos);
            empty = false;
        }

        if !allow_empty && empty {
            self.error(n, format!("{where_} should not be empty. please remove this section if it's unnecessary"));
        }
    }

    pub fn parse_section_mapping(
        &mut self,
        section: &str,
        n: &Node,
        allow_empty: bool,
        case_sensitive: bool,
        f: impl FnMut(&mut Self, Entry),
    ) {
        let where_ = sprintf_q("%q section", section);
        self.parse_mapping(&where_, n, allow_empty, case_sensitive, f);
    }

    fn parse_schedule_event(&mut self, pos: Pos, n: &Node) -> Option<ScheduledEvent> {
        if !self.check_sequence("schedule", n, false) {
            return None;
        }

        let mut schedules = Vec::with_capacity(n.content.len());
        for c in &n.content {
            let mut entry = ScheduleEntry::default();
            let mut saw_cron = false;
            self.parse_mapping("element of \"schedule\" section", c, false, true, |p, e| match e.id.as_str() {
                "cron" => {
                    saw_cron = true;
                    let s = p.parse_string(&e.val, false);
                    if !s.value.is_empty() {
                        entry.cron = Some(s);
                    }
                }
                "timezone" => {
                    let s = p.parse_string(&e.val, false);
                    if !s.value.is_empty() {
                        entry.timezone = Some(s);
                    }
                }
                _ => p.unexpected_key(&e.key, "element of \"schedule\" section", &["cron", "timezone"]),
            });
            if !saw_cron && c.kind == Kind::Mapping && !c.content.is_empty() {
                // "cron" is required since "timezone" was added: the entry would have nothing to run on
                // https://github.com/actions/languageservices/commit/a7f581bd
                self.error(
                    c,
                    "\"cron\" is missing in the element of \"schedule\" section. a schedule needs a cron expression, \"timezone\" alone does not schedule anything",
                );
            }
            if entry.cron.is_some() {
                schedules.push(entry);
            }
        }

        Some(ScheduledEvent { schedules, pos })
    }

    fn parse_workflow_dispatch_event_input(&mut self, name: Str, n: &Node) -> DispatchInput {
        let mut ret = DispatchInput {
            name,
            description: None,
            required: None,
            default: None,
            ty: WorkflowDispatchEventInputType::None,
            options: None,
        };

        self.parse_mapping("input settings of workflow_dispatch event", n, true, true, |p, e| match e.id.as_str() {
            "description" => ret.description = Some(p.parse_string(&e.val, true)),
            "required" => ret.required = p.parse_bool(&e.val),
            "default" => ret.default = Some(p.parse_string(&e.val, true)),
            "type" => {
                if !p.check_string(&e.val, false) {
                    return;
                }
                ret.ty = match e.val.value.as_str() {
                    "string" => WorkflowDispatchEventInputType::String,
                    "number" => WorkflowDispatchEventInputType::Number,
                    "boolean" => WorkflowDispatchEventInputType::Boolean,
                    "choice" => WorkflowDispatchEventInputType::Choice,
                    "environment" => WorkflowDispatchEventInputType::Environment,
                    v => {
                        let m = format!(
                            "input type of workflow_dispatch event must be one of \"string\", \"number\", \"boolean\", \"choice\", \"environment\" but got {}",
                            go_quote(v)
                        );
                        p.error(&e.val, m);
                        ret.ty
                    }
                };
            }
            "options" => ret.options = p.parse_string_sequence("options", &e.val, false, true),
            _ => p.unexpected_key(&e.key, "inputs", &["description", "required", "default", "type", "options"]),
        });

        ret
    }

    fn parse_workflow_dispatch_event(&mut self, pos: Pos, n: &Node) -> WorkflowDispatchEvent {
        let mut ret = WorkflowDispatchEvent { inputs: None, pos };

        self.parse_section_mapping("workflow_dispatch", n, true, true, |p, e| {
            if e.id != "inputs" {
                p.unexpected_key(&e.key, "workflow_dispatch", &["inputs"]);
                return;
            }
            let mut inputs = IndexMap::new();
            p.parse_section_mapping("inputs", &e.val, true, false, |p, e| {
                inputs.insert(e.id, p.parse_workflow_dispatch_event_input(e.key, &e.val));
            });
            ret.inputs = Some(inputs);
        });

        ret
    }

    fn parse_repository_dispatch_event(&mut self, pos: Pos, n: &Node) -> RepositoryDispatchEvent {
        let mut ret = RepositoryDispatchEvent { types: None, pos };

        // Omitting 'types' is ok. Then all types trigger the workflow
        self.parse_section_mapping("repository_dispatch", n, true, true, |p, e| {
            if e.id == "types" {
                ret.types = p.parse_string_or_string_sequence("types", &e.val, false, false);
            } else {
                p.unexpected_key(&e.key, "repository_dispatch", &["types"]);
            }
        });

        ret
    }

    fn parse_webhook_event_filter(&mut self, name: Str, n: &Node) -> WebhookEventFilter {
        // A filter with no value ("tags:") is accepted by GitHub. An empty list is still reported, like actionlint does
        if n.kind == Kind::Scalar && n.tag == "!!null" {
            return WebhookEventFilter { name, values: Vec::new() };
        }
        let values = self.parse_string_or_string_sequence(&name.value, n, false, false).unwrap_or_default();
        WebhookEventFilter { name, values }
    }

    fn parse_webhook_event(&mut self, name: Str, n: &Node) -> WebhookEvent {
        let mut ret = WebhookEvent {
            pos: name.pos,
            hook: name,
            types: None,
            branches: None,
            branches_ignore: None,
            tags: None,
            tags_ignore: None,
            paths: None,
            paths_ignore: None,
            workflows: None,
        };

        // 'tags', 'tags-ignore', 'branches', 'branches-ignore' can be empty since setting empty values to them is
        // sometimes necessary.
        // https://github.community/t/using-on-push-tags-ignore-and-paths-ignore-together/16931
        let hook = ret.hook.value.clone();
        self.parse_section_mapping(&hook, n, true, true, |p, e| {
            // A glob pattern cannot be empty, but the 'glob' rule checks it with a better message. So the parser
            // allows empty patterns here.
            match e.id.as_str() {
                "types" => ret.types = p.parse_string_or_string_sequence(&e.key.value, &e.val, false, false),
                "branches" => ret.branches = Some(p.parse_webhook_event_filter(e.key, &e.val)),
                "branches-ignore" => ret.branches_ignore = Some(p.parse_webhook_event_filter(e.key, &e.val)),
                "tags" => ret.tags = Some(p.parse_webhook_event_filter(e.key, &e.val)),
                "tags-ignore" => ret.tags_ignore = Some(p.parse_webhook_event_filter(e.key, &e.val)),
                "paths" => ret.paths = Some(p.parse_webhook_event_filter(e.key, &e.val)),
                "paths-ignore" => ret.paths_ignore = Some(p.parse_webhook_event_filter(e.key, &e.val)),
                "workflows" => ret.workflows = p.parse_string_or_string_sequence(&e.key.value, &e.val, false, false),
                _ => p.unexpected_key(
                    &e.key,
                    &hook,
                    &[
                        "types",
                        "branches",
                        "branches-ignore",
                        "tags",
                        "tags-ignore",
                        "paths",
                        "paths-ignore",
                        "workflows",
                    ],
                ),
            }
        });

        ret
    }

    fn parse_workflow_call_event_input(&mut self, id: String, name: Str, n: &Node) -> WorkflowCallEventInput {
        let mut ret = WorkflowCallEventInput {
            name,
            description: None,
            default: None,
            required: None,
            ty: WorkflowCallEventInputType::Invalid,
            id,
        };
        let mut typed = false;

        self.parse_mapping("input of workflow_call event", n, true, true, |p, e| match e.id.as_str() {
            "description" => ret.description = Some(p.parse_string(&e.val, true)),
            "required" => ret.required = p.parse_bool(&e.val),
            "default" => ret.default = Some(p.parse_string(&e.val, true)),
            "type" => {
                typed = true;
                if !p.check_string(&e.val, false) {
                    return;
                }
                match e.val.value.as_str() {
                    "boolean" => ret.ty = WorkflowCallEventInputType::Boolean,
                    "number" => ret.ty = WorkflowCallEventInputType::Number,
                    "string" => ret.ty = WorkflowCallEventInputType::String,
                    v => {
                        let m = format!(
                            "invalid value {} for input type of workflow_call event. it must be one of \"boolean\", \"number\", or \"string\"",
                            go_quote(v)
                        );
                        p.error(&e.val, m);
                    }
                }
            }
            _ => p.unexpected_key(&e.key, "inputs at workflow_call event", &["description", "required", "default", "type"]),
        });

        if !typed {
            let m = format!("\"type\" is missing at {} input of workflow_call event", go_quote(&ret.name.value));
            self.error_at(ret.name.pos, m);
        }

        ret
    }

    fn parse_workflow_call_event_secret(&mut self, name: Str, n: &Node) -> WorkflowCallEventSecret {
        let mut ret = WorkflowCallEventSecret { name, description: None, required: None };

        self.parse_mapping("secret of workflow_call event", n, true, true, |p, e| match e.id.as_str() {
            "description" => ret.description = Some(p.parse_string(&e.val, true)),
            "required" => ret.required = p.parse_bool(&e.val),
            _ => p.unexpected_key(&e.key, "secrets", &["description", "required"]),
        });

        ret
    }

    fn parse_workflow_call_event_output(&mut self, name: Str, n: &Node) -> WorkflowCallEventOutput {
        let mut output = WorkflowCallEventOutput { name, description: None, value: None };

        self.parse_mapping("output of workflow_call event", n, true, true, |p, e| match e.id.as_str() {
            "description" => output.description = Some(p.parse_string(&e.val, true)),
            "value" => output.value = Some(p.parse_string(&e.val, false)),
            _ => p.unexpected_key(&e.key, "outputs at workflow_call event", &["description", "value"]),
        });

        if output.value.is_none() {
            let m = format!("\"value\" is missing at {} output of workflow_call event", go_quote(&output.name.value));
            self.error_at(output.name.pos, m);
        }

        output
    }

    fn parse_workflow_call_event(&mut self, pos: Pos, n: &Node) -> WorkflowCallEvent {
        let mut ret = WorkflowCallEvent { inputs: None, secrets: None, outputs: None, pos };

        self.parse_section_mapping("workflow_call", n, true, true, |p, e| match e.id.as_str() {
            "inputs" => {
                let mut inputs = Vec::new();
                p.parse_section_mapping("inputs", &e.val, true, false, |p, e| {
                    inputs.push(p.parse_workflow_call_event_input(e.id, e.key, &e.val));
                });
                ret.inputs = Some(inputs);
            }
            "secrets" => {
                let mut secrets = IndexMap::new();
                p.parse_section_mapping("secrets", &e.val, true, false, |p, e| {
                    secrets.insert(e.id, p.parse_workflow_call_event_secret(e.key, &e.val));
                });
                ret.secrets = Some(secrets);
            }
            "outputs" => {
                let mut outputs = IndexMap::new();
                p.parse_section_mapping("outputs", &e.val, true, false, |p, e| {
                    outputs.insert(e.id, p.parse_workflow_call_event_output(e.key, &e.val));
                });
                ret.outputs = Some(outputs);
            }
            _ => p.unexpected_key(&e.key, "workflow_call", &["inputs", "secrets", "outputs"]),
        });

        ret
    }

    fn parse_image_version_event(&mut self, pos: Pos, n: &Node) -> ImageVersionEvent {
        let mut ret = ImageVersionEvent { types: None, names: None, versions: None, pos };

        self.parse_section_mapping("image_version", n, true, true, |p, e| match e.id.as_str() {
            "types" => ret.types = p.parse_string_or_string_sequence(&e.key.value, &e.val, false, false),
            "names" => ret.names = p.parse_string_sequence("names", &e.val, false, false),
            "versions" => ret.versions = p.parse_string_sequence("versions", &e.val, false, false),
            _ => p.unexpected_key(&e.key, "image_version", &["types", "names", "versions"]),
        });

        ret
    }

    fn parse_event_with_no_config(&mut self, n: &Node) -> Option<Event> {
        let s = self.parse_string(n, false);
        let pos = pos_at(n);
        Some(match s.value.as_str() {
            "" => return None,
            "schedule" => {
                self.error(n, "schedule event must be configured with mapping");
                return None;
            }
            "repository_dispatch" => Event::RepositoryDispatch(RepositoryDispatchEvent { types: None, pos }),
            "workflow_dispatch" => Event::WorkflowDispatch(WorkflowDispatchEvent { inputs: None, pos }),
            "workflow_call" => {
                Event::WorkflowCall(WorkflowCallEvent { inputs: None, secrets: None, outputs: None, pos })
            }
            "image_version" => Event::ImageVersion(ImageVersionEvent { types: None, names: None, versions: None, pos }),
            _ => Event::Webhook(Box::new(WebhookEvent {
                hook: s,
                types: None,
                branches: None,
                branches_ignore: None,
                tags: None,
                tags_ignore: None,
                paths: None,
                paths_ignore: None,
                workflows: None,
                pos,
            })),
        })
    }

    fn parse_events(&mut self, n: &Node) -> Option<Vec<Event>> {
        match n.kind {
            Kind::Scalar => Some(self.parse_event_with_no_config(n).into_iter().collect()),
            Kind::Mapping => {
                let mut ret = Vec::new();
                self.parse_section_mapping("on", n, false, true, |p, e| {
                    let pos = e.key.pos;
                    match e.id.as_str() {
                        "schedule" => {
                            if let Some(s) = p.parse_schedule_event(pos, &e.val) {
                                ret.push(Event::Schedule(s));
                            }
                        }
                        "workflow_dispatch" => {
                            ret.push(Event::WorkflowDispatch(p.parse_workflow_dispatch_event(pos, &e.val)))
                        }
                        "repository_dispatch" => {
                            ret.push(Event::RepositoryDispatch(p.parse_repository_dispatch_event(pos, &e.val)))
                        }
                        "workflow_call" => ret.push(Event::WorkflowCall(p.parse_workflow_call_event(pos, &e.val))),
                        "image_version" => ret.push(Event::ImageVersion(p.parse_image_version_event(pos, &e.val))),
                        _ => ret.push(Event::Webhook(Box::new(p.parse_webhook_event(e.key, &e.val)))),
                    }
                });
                Some(ret)
            }
            Kind::Sequence => {
                self.check_not_empty("on", n.content.len(), n);
                Some(n.content.iter().filter_map(|c| self.parse_event_with_no_config(c)).collect())
            }
            _ => {
                let m = format!(
                    "\"on\" section value is expected to be mapping or sequence but found {} node",
                    n.kind.name()
                );
                self.error(n, m);
                None
            }
        }
    }

    fn parse_permissions(&mut self, pos: Pos, n: &Node) -> Permissions {
        let mut ret = Permissions { all: None, scopes: None, pos };

        if n.kind == Kind::Scalar {
            ret.all = Some(self.parse_string(n, false));
        } else {
            // XXX: Is the permission scope case insensitive?
            let mut scopes = IndexMap::new();
            self.parse_section_mapping("permissions", n, true, false, |p, e| {
                let value = p.parse_string(&e.val, false);
                scopes.insert(e.id, PermissionScope { name: e.key, value });
            });
            ret.scopes = Some(scopes);
        }

        ret
    }

    fn parse_cache_mode(&mut self, n: &Node) -> Str {
        let mode = self.parse_string(n, false);
        if !mode.value.is_empty() && !matches!(mode.value.as_str(), "read" | "write" | "write-only" | "none") {
            let m = format!(
                "{} is invalid for cache-mode. available values are \"read\", \"write\", \"write-only\", \"none\"",
                go_quote(&mode.value)
            );
            self.error(n, m);
        }
        mode
    }

    fn parse_env(&mut self, n: &Node) -> Env {
        if n.kind == Kind::Scalar {
            return Env {
                expression: self.parse_expression(n, "mapping value for \"env\" section"),
                ..Default::default()
            };
        }
        let mut env = Env { vars: Some(IndexMap::new()), ..Default::default() };
        self.parse_env_entries(&mut env, n);
        env
    }

    fn parse_env_entries(&mut self, env: &mut Env, n: &Node) {
        self.parse_section_mapping("env", n, false, false, |p, e| {
            if e.id == INSERT_DIRECTIVE_ID {
                // `${{ insert }}: ${{ matrix.env }}`, or `${{ insert }}:` with a mapping
                if e.val.kind == Kind::Mapping {
                    p.parse_env_entries(env, &e.val);
                } else if let Some(v) = p.parse_inserted_mapping(&e.val) {
                    env.inserts.push(v);
                }
                return;
            }
            let value = p.parse_string(&e.val, true);
            env.vars.get_or_insert_default().insert(e.id, EnvVar { name: e.key, value });
        });
    }

    /// Parses the value of a `${{ insert }}` key which is not a mapping: it must be an expression which evaluates to
    /// a mapping.
    fn parse_inserted_mapping(&mut self, n: &Node) -> Option<Str> {
        if n.kind != Kind::Scalar {
            let m = format!(
                "the value of the \"${{{{ insert }}}}\" key must be a mapping or an expression which evaluates to a mapping but found {} node",
                n.kind.name()
            );
            self.error(n, m);
            return None;
        }
        self.parse_expression(n, "mapping value for \"${{ insert }}\" key")
    }

    /// The "run" section of the defaults of a job can be one expression. The schema of GitHub does not allow an
    /// expression there in the defaults of a workflow, so `expr_run` is false for it.
    fn parse_defaults(&mut self, pos: Pos, n: &Node, expr_run: bool) -> Defaults {
        let mut ret = Defaults { run: None, pos };

        self.parse_section_mapping("defaults", n, false, true, |p, e| {
            if e.id != "run" {
                p.unexpected_key(&e.key, "defaults", &["run"]);
                return;
            }
            let mut run = DefaultsRun { shell: None, working_directory: None, expression: None, pos: e.key.pos };

            if expr_run && let Some(x) = p.may_parse_expression(&e.val) {
                // The shell and the working directory are chosen by the expression: rules treat them as unknown
                run.shell = Some(x.clone());
                run.working_directory = Some(x.clone());
                run.expression = Some(x);
                ret.run = Some(run);
                return;
            }

            p.parse_section_mapping("run", &e.val, false, true, |p, e| match e.id.as_str() {
                "shell" => run.shell = Some(p.parse_string(&e.val, false)),
                "working-directory" => run.working_directory = Some(p.parse_string(&e.val, false)),
                _ => p.unexpected_key(&e.key, "run", &["shell", "working-directory"]),
            });
            ret.run = Some(run);
        });

        if ret.run.is_none() {
            self.error(n, "\"defaults\" section should have \"run\" section");
        }

        ret
    }

    fn parse_concurrency(&mut self, pos: Pos, n: &Node) -> Concurrency {
        let mut ret =
            Concurrency { group: None, cancel_in_progress: None, queue: None, bare: false, expression: None, pos };

        if n.kind == Kind::Scalar {
            let group = self.parse_string(n, false);
            if self.may_parse_expression(n).is_some() {
                ret.expression = Some(group.clone());
            } else {
                ret.bare = true;
            }
            ret.group = Some(group);
            return ret;
        }

        self.parse_section_mapping("concurrency", n, false, true, |p, e| match e.id.as_str() {
            "group" => ret.group = Some(p.parse_string(&e.val, false)),
            "cancel-in-progress" => ret.cancel_in_progress = p.parse_bool(&e.val),
            "queue" => {
                let queue = p.parse_string(&e.val, false);
                // A literal such as `${{ 'max' }}` is known as well as `max`
                if let Some(q) = literal_string(Some(&queue))
                    && q != "max"
                    && q != "single"
                {
                    let m = format!(
                        "invalid value {} for \"queue\" in \"concurrency\" section. valid values are \"max\" and \"single\"",
                        go_quote(&q)
                    );
                    p.error(&e.val, m);
                }
                ret.queue = Some(queue);
            }
            _ => p.unexpected_key(&e.key, "concurrency", &["cancel-in-progress", "group", "queue"]),
        });
        if ret.group.is_none() {
            self.error_at(pos, "group name is missing in \"concurrency\" section");
        }
        if literal_string(ret.queue.as_ref()).is_some_and(|q| q == "max")
            && literal_true(ret.cancel_in_progress.as_ref())
            && let Some(q) = &ret.queue
        {
            let p = q.pos;
            self.error_at(
                p,
                "\"queue: max\" cannot be combined with \"cancel-in-progress: true\" in \"concurrency\" section",
            );
        }
        ret
    }

    fn parse_environment(&mut self, pos: Pos, n: &Node) -> Environment {
        let mut ret = Environment { name: None, expression: None, url: None, deployment: None, pos };

        if n.kind == Kind::Scalar {
            let name = self.parse_string(n, false);
            if self.may_parse_expression(n).is_some() {
                ret.expression = Some(name.clone());
            }
            ret.name = Some(name);
            return ret;
        }

        self.parse_section_mapping("environment", n, false, true, |p, e| match e.id.as_str() {
            "name" => ret.name = Some(p.parse_string(&e.val, false)),
            "url" => ret.url = Some(p.parse_string(&e.val, false)),
            "deployment" => ret.deployment = p.parse_bool(&e.val),
            _ => p.unexpected_key(&e.key, "environment", &["deployment", "name", "url"]),
        });
        if ret.name.is_none() {
            self.error_at(pos, "name is missing in \"environment\" section");
        }
        ret
    }

    fn parse_outputs(&mut self, n: &Node) -> IndexMap<String, Output> {
        let mut ret = IndexMap::new();
        self.parse_section_mapping("outputs", n, false, false, |p, e| {
            let value = p.parse_string(&e.val, true);
            ret.insert(e.id, Output { name: e.key, value });
        });
        self.check_not_empty("outputs", ret.len(), n);
        ret
    }

    fn parse_raw_yaml_value(&mut self, n: &Node) -> Option<RawYamlValue> {
        match n.kind {
            Kind::Scalar => Some(RawYamlValue::String {
                value: n.value.clone(),
                string_tag: n.tag == "!!str",
                pos: pos_at(n),
                str: Some(Box::new(self.new_string(n))),
            }),
            Kind::Sequence => {
                let elems = n.content.iter().filter_map(|c| self.parse_raw_yaml_value(c)).collect();
                Some(RawYamlValue::Array { elems, pos: pos_at(n) })
            }
            Kind::Mapping => {
                let mut props = IndexMap::new();
                self.parse_mapping("matrix row value", n, true, false, |p, e| {
                    if let Some(v) = p.parse_raw_yaml_value(&e.val) {
                        props.insert(e.id, v);
                    }
                });
                Some(RawYamlValue::Object { props, pos: pos_at(n) })
            }
            _ => {
                self.error(n, format!("unexpected {} node on parsing value in matrix row", n.kind.name()));
                None
            }
        }
    }

    fn parse_matrix_combinations(&mut self, sec: &str, n: &Node) -> Option<MatrixCombinations> {
        if n.kind == Kind::Scalar {
            return Some(MatrixCombinations {
                combinations: Vec::new(),
                expression: self.parse_expression(n, "array of matrix combination"),
            });
        }

        if !self.check_sequence(sec, n, false) {
            return None;
        }

        let mut ret = Vec::with_capacity(n.content.len());
        for c in &n.content {
            if c.kind == Kind::Scalar {
                if let Some(e) = self.parse_expression(c, "mapping of matrix combination") {
                    ret.push(MatrixCombination { assigns: None, expression: Some(e) });
                }
                continue;
            }

            let mut assigns = IndexMap::new();
            let where_ = sprintf_q("element in %q section", sec);
            self.parse_mapping(&where_, c, false, false, |p, e| {
                if let Some(v) = p.parse_raw_yaml_value(&e.val) {
                    assigns.insert(e.id, MatrixAssign { key: e.key, value: v });
                }
            });
            ret.push(MatrixCombination { assigns: Some(assigns), expression: None });
        }
        Some(MatrixCombinations { combinations: ret, expression: None })
    }

    fn parse_matrix(&mut self, pos: Pos, n: &Node) -> Matrix {
        if n.kind == Kind::Scalar {
            return Matrix { expression: self.parse_expression(n, "matrix"), pos: pos_at(n), ..Default::default() };
        }

        let mut ret = Matrix { pos, ..Default::default() };
        let mut rows = IndexMap::new();

        self.parse_section_mapping("matrix", n, false, false, |p, e| match e.id.as_str() {
            "include" => ret.include = p.parse_matrix_combinations("include", &e.val),
            "exclude" => ret.exclude = p.parse_matrix_combinations("exclude", &e.val),
            _ => {
                if e.val.kind == Kind::Scalar {
                    let expression = p.parse_expression(&e.val, "array value for matrix variations");
                    rows.insert(e.id, MatrixRow { name: None, values: Vec::new(), expression });
                    return;
                }

                if !p.check_sequence("matrix values", &e.val, false) {
                    return;
                }

                let values = e.val.content.iter().filter_map(|c| p.parse_raw_yaml_value(c)).collect();
                rows.insert(e.id, MatrixRow { name: Some(e.key), values, expression: None });
            }
        });

        ret.rows = Some(rows);
        ret
    }

    fn parse_max_parallel(&mut self, n: &Node) -> Option<Int> {
        let i = self.parse_int(n);
        if let Some(i) = &i
            && i.expression.is_none()
            && i.value <= 0
        {
            self.error(n, format!("value at \"max-parallel\" must be greater than zero: {}", i.value));
        }
        i
    }

    fn parse_strategy(&mut self, pos: Pos, n: &Node) -> Strategy {
        let mut ret = Strategy { matrix: None, expression: None, fail_fast: None, max_parallel: None, pos };

        if let Some(x) = self.may_parse_expression(n) {
            // `strategy: ${{ fromJSON(needs.setup.outputs.strategy) }}`: the matrix is not known
            ret.matrix = Some(Matrix { expression: Some(x.clone()), pos: pos_at(n), ..Default::default() });
            ret.expression = Some(x);
            return ret;
        }

        self.parse_section_mapping("strategy", n, false, true, |p, e| match e.id.as_str() {
            "matrix" => ret.matrix = Some(p.parse_matrix(e.key.pos, &e.val)),
            "fail-fast" => ret.fail_fast = p.parse_bool(&e.val),
            "max-parallel" => ret.max_parallel = p.parse_max_parallel(&e.val),
            _ => p.unexpected_key(&e.key, "strategy", &["matrix", "fail-fast", "max-parallel"]),
        });

        ret
    }

    fn parse_credentials(&mut self, pos: Pos, n: &Node) -> Option<Credentials> {
        let mut ret = Credentials { username: None, password: None, expression: None, pos };

        if let Some(e) = self.may_parse_expression(n) {
            ret.expression = Some(e);
            return Some(ret);
        }

        self.parse_section_mapping("credentials", n, false, true, |p, e| match e.id.as_str() {
            "username" => ret.username = Some(p.parse_string(&e.val, false)),
            "password" => ret.password = Some(p.parse_string(&e.val, false)),
            _ => p.unexpected_key(&e.key, "credentials", &["username", "password"]),
        });

        if ret.username.is_none() || ret.password.is_none() {
            self.error_at(pos, "both \"username\" and \"password\" must be specified in \"credentials\" section");
            return None;
        }

        Some(ret)
    }

    fn parse_container(&mut self, sec: &str, pos: Pos, n: &Node) -> Container {
        let mut ret = Container {
            image: None,
            expression: None,
            credentials: None,
            env: None,
            ports: None,
            ports_expression: None,
            volumes: None,
            volumes_expression: None,
            options: None,
            command: None,
            entrypoint: None,
            pos,
        };
        let mut keys = vec!["image", "credentials", "env", "ports", "volumes", "options"];
        let services = sec == "services";
        if services {
            keys.extend(["command", "entrypoint"]);
        }

        if n.kind == Kind::Scalar {
            // When only an image is given, the image keyword can be omitted
            let image = self.parse_string(n, false);
            if self.may_parse_expression(n).is_some() {
                // `container: ${{ matrix.container }}`: an image name or a whole configuration
                ret.expression = Some(image.clone());
            }
            ret.image = Some(image);
            return ret;
        }

        self.parse_section_mapping(sec, n, false, true, |p, e| match e.id.as_str() {
            "image" => ret.image = Some(p.parse_string(&e.val, false)),
            "credentials" => ret.credentials = p.parse_credentials(e.key.pos, &e.val),
            "env" => ret.env = Some(p.parse_env(&e.val)),
            "ports" => match p.may_parse_expression(&e.val) {
                Some(x) => ret.ports_expression = Some(x),
                None => ret.ports = p.parse_string_sequence("ports", &e.val, true, false),
            },
            "volumes" => match p.may_parse_expression(&e.val) {
                Some(x) => ret.volumes_expression = Some(x),
                None => ret.volumes = p.parse_string_sequence("volumes", &e.val, true, false),
            },
            "options" => ret.options = Some(p.parse_string(&e.val, true)),
            "command" if services => ret.command = Some(p.parse_string(&e.val, true)),
            "entrypoint" if services => ret.entrypoint = Some(p.parse_string(&e.val, true)),
            _ => p.unexpected_key(&e.key, sec, &keys),
        });

        if ret.image.is_none() {
            self.error_at(pos, format!("\"image\" is missing in {} section", go_quote(sec)));
        }

        ret
    }

    fn parse_services(&mut self, n: &Node) -> Services {
        let mut ret = Services { value: None, expression: None, pos: pos_at(n) };
        if let Some(e) = self.may_parse_expression(n) {
            ret.expression = Some(e);
        } else {
            // XXX: Is the key case-insensitive?
            let mut ss = IndexMap::new();
            self.parse_section_mapping("services", n, false, false, |p, e| {
                let container = p.parse_container("services", e.key.pos, &e.val);
                ss.insert(e.id, Service { name: e.key, container });
            });
            ret.value = Some(ss);
        }
        ret
    }

    fn parse_timeout_minutes(&mut self, n: &Node) -> Option<Float> {
        let f = self.parse_float(n);
        if let Some(f) = &f
            && f.expression.is_none()
            && f.value <= 0.0
        {
            self.error(
                n,
                format!("value at \"timeout-minutes\" must be greater than zero: {}", go_format_float(f.value)),
            );
        }
        f
    }

    fn parse_step_exec_action(&mut self, entries: &[Entry], is_docker: bool) -> ExecAction {
        let mut ret = ExecAction::default();

        for e in entries {
            match e.id.as_str() {
                "uses" => ret.uses = Some(self.parse_string(&e.val, false)),
                "with" => {
                    ret.inputs = Some(IndexMap::new());
                    if let Some(x) = self.may_parse_expression(&e.val) {
                        // `with: ${{ fromJSON(vars.INPUTS) }}`: the inputs are not known
                        ret.inputs_expression = Some(x);
                        continue;
                    }
                    self.parse_section_mapping("with", &e.val, false, false, |p, e| {
                        if e.id == INSERT_DIRECTIVE_ID {
                            p.parse_input_insert(&mut ret, &e.val);
                            return;
                        }
                        match e.id.as_str() {
                            // https://docs.github.com/en/actions/learn-github-actions/workflow-syntax-for-github-actions#jobsjob_idstepswithentrypoint
                            "entrypoint" if is_docker => ret.entrypoint = Some(p.parse_string(&e.val, false)),
                            // https://docs.github.com/en/actions/learn-github-actions/workflow-syntax-for-github-actions#jobsjob_idstepswithargs
                            "args" if is_docker => ret.args = Some(p.parse_string(&e.val, true)),
                            _ => {
                                let value = p.parse_string(&e.val, true);
                                ret.inputs.get_or_insert_default().insert(e.id, Input { name: e.key, value });
                            }
                        }
                    });
                }
                "id" | "if" | "name" | "env" | "continue-on-error" | "timeout-minutes" | "background" => {}
                _ => self.unexpected_key(
                    &e.key,
                    "step to execute action",
                    &["id", "if", "name", "env", "continue-on-error", "timeout-minutes", "background", "uses", "with"],
                ),
            }
        }

        // `uses` is never `None` because `parse_step` checks the `uses` key in advance
        ret
    }

    /// Parses the value of a `${{ insert }}` key in the "with" section of a step.
    fn parse_input_insert(&mut self, a: &mut ExecAction, n: &Node) {
        if n.kind == Kind::Mapping {
            // `${{ insert }}:` with a mapping is the same as writing the entries in the section
            self.parse_section_mapping("with", n, false, false, |p, e| {
                if e.id == INSERT_DIRECTIVE_ID {
                    p.parse_input_insert(a, &e.val);
                    return;
                }
                let value = p.parse_string(&e.val, true);
                a.inputs.get_or_insert_default().insert(e.id, Input { name: e.key, value });
            });
            return;
        }
        if let Some(v) = self.parse_inserted_mapping(n) {
            a.input_inserts.push(v);
        }
    }

    fn parse_step_exec_run(&mut self, entries: &[Entry]) -> ExecRun {
        let mut ret = ExecRun { run: None, shell: None, working_directory: None, run_pos: None };

        for e in entries {
            match e.id.as_str() {
                "run" => {
                    ret.run = Some(self.parse_string(&e.val, false));
                    ret.run_pos = Some(e.key.pos);
                }
                "shell" => ret.shell = Some(self.parse_string(&e.val, false)),
                "working-directory" => ret.working_directory = Some(self.parse_string(&e.val, false)),
                "id" | "if" | "name" | "env" | "continue-on-error" | "timeout-minutes" | "background" => {}
                _ => self.unexpected_key(
                    &e.key,
                    "step to run shell command",
                    &[
                        "id",
                        "if",
                        "name",
                        "env",
                        "continue-on-error",
                        "timeout-minutes",
                        "background",
                        "run",
                        "shell",
                        "working-directory",
                    ],
                ),
            }
        }

        // `run` is never `None` because `parse_step` checks the `run` key in advance
        ret
    }

    /// Parses a 'wait' or 'wait-all' step, which waits for background steps.
    fn parse_step_exec_wait(&mut self, entries: &[Entry]) -> ExecWait {
        let mut ret = ExecWait::default();
        let mut wait_given = false;

        for e in entries {
            match e.id.as_str() {
                "wait" => {
                    wait_given = true;
                    ret.names = self.parse_string_or_string_sequence("wait", &e.val, false, false);
                }
                "wait-all" => {
                    // 'wait-all' takes no arguments. The official schema types the value as null or boolean, so both
                    // `wait-all:` and `wait-all: true` are valid. GitHub refuses the workflow on `wait-all: false`.
                    let v = &e.val;
                    if v.kind != Kind::Scalar || (v.tag != "!!null" && v.tag != "!!bool") {
                        let m = format!(
                            "\"wait-all\" takes no arguments. it must be empty or a boolean value (e.g. \"wait-all:\" or \"wait-all: true\") but found {} node with {} tag",
                            v.kind.name(),
                            go_quote(&v.tag)
                        );
                        self.error(v, m);
                    } else if v.tag == "!!bool" && !v.value.eq_ignore_ascii_case("true") {
                        let m = format!(
                            "\"wait-all: {}\" is rejected by GitHub. write \"wait-all:\" or \"wait-all: true\", or remove the step",
                            v.value
                        );
                        self.error(v, m);
                    }
                    ret.all = true;
                    ret.all_pos = Some(e.key.pos);
                }
                // GitHub refuses the workflow when 'if', 'env', 'continue-on-error' or 'timeout-minutes' is set on a
                // 'wait', 'wait-all' or 'cancel' step, although its schema lists 'continue-on-error' for them.
                "id" | "name" => {}
                _ => self.unexpected_key(
                    &e.key,
                    "step to wait for background steps",
                    &["id", "name", "wait", "wait-all"],
                ),
            }
        }

        // 'wait' and 'wait-all' are mutually exclusive
        if wait_given
            && ret.all
            && let Some(pos) = ret.all_pos
        {
            self.error_at(pos, "\"wait\" and \"wait-all\" cannot be specified in the same step");
        }

        ret
    }

    /// Parses a 'cancel' step, which cancels a running background step.
    fn parse_step_exec_cancel(&mut self, entries: &[Entry]) -> ExecCancel {
        let mut ret = ExecCancel::default();

        for e in entries {
            match e.id.as_str() {
                // The 'cancel' step targets a single background step by its ID (not a list)
                "cancel" => ret.name = Some(self.parse_string(&e.val, false)),
                // See parse_step_exec_wait for the keys GitHub refuses here
                "id" | "name" => {}
                _ => self.unexpected_key(&e.key, "step to cancel background steps", &["id", "name", "cancel"]),
            }
        }

        ret
    }

    /// Parses a 'parallel' step, which runs a group of steps in parallel.
    fn parse_step_exec_parallel(&mut self, entries: &[Entry]) -> ExecParallel {
        let mut ret = ExecParallel::default();

        for e in entries {
            match e.id.as_str() {
                "parallel" => ret.steps = self.parse_steps("parallel", &e.val),
                // GitHub refuses the workflow when any other key ('id', 'if', 'name', 'env', 'continue-on-error',
                // 'timeout-minutes') is set on a 'parallel' step.
                _ => self.unexpected_key(&e.key, "step to run steps in parallel", &["parallel"]),
            }
        }

        ret
    }

    fn parse_step(&mut self, sec: &str, n: &Node) -> Step {
        #[derive(PartialEq)]
        enum StepKind {
            Unknown,
            Action,
            Docker,
            Run,
            Wait,
            Cancel,
            Parallel,
        }

        let mut ret = Step { pos: pos_at(n), ..Default::default() };
        let mut kind = StepKind::Unknown;
        let mut entries = Vec::new();
        let where_ = format!("element of {} section", go_quote(sec));
        self.parse_mapping(&where_, n, false, true, |_, e| entries.push(e));

        for e in &entries {
            match e.id.as_str() {
                "id" => ret.id = Some(self.parse_string(&e.val, false)),
                "if" => ret.if_ = Some(self.parse_string(&e.val, false)),
                "name" => ret.name = Some(self.parse_string(&e.val, true)),
                "env" => ret.env = Some(self.parse_env(&e.val)),
                "continue-on-error" => ret.continue_on_error = self.parse_bool(&e.val),
                "timeout-minutes" => {
                    ret.timeout_minutes = self.parse_timeout_minutes(&e.val);
                    ret.timeout_key = Some(e.key.pos);
                }
                "background" => ret.background = self.parse_bool(&e.val),
                "uses" => {
                    kind = if e.val.value.starts_with("docker://") { StepKind::Docker } else { StepKind::Action };
                }
                // Unexpected keys are checked by the parse_step_exec_* functions later
                "run" => kind = StepKind::Run,
                "wait" | "wait-all" => kind = StepKind::Wait,
                "cancel" => kind = StepKind::Cancel,
                "parallel" => kind = StepKind::Parallel,
                _ => {}
            }
        }

        ret.exec = match kind {
            StepKind::Action | StepKind::Docker => {
                Some(Exec::Action(self.parse_step_exec_action(&entries, kind == StepKind::Docker)))
            }
            StepKind::Run => Some(Exec::Run(self.parse_step_exec_run(&entries))),
            StepKind::Wait => Some(Exec::Wait(self.parse_step_exec_wait(&entries))),
            StepKind::Cancel => Some(Exec::Cancel(self.parse_step_exec_cancel(&entries))),
            StepKind::Parallel => Some(Exec::Parallel(self.parse_step_exec_parallel(&entries))),
            StepKind::Unknown => {
                self.error(n, "step must run script with \"run\" section or run action with \"uses\" section");
                None
            }
        };

        ret
    }

    pub(crate) fn parse_steps(&mut self, sec: &str, n: &Node) -> Option<Vec<Step>> {
        if !self.check_sequence(sec, n, false) {
            return None;
        }
        Some(n.content.iter().map(|c| self.parse_step(sec, c)).collect())
    }

    fn parse_runs_on(&mut self, n: &Node) -> Runner {
        if let Some(expr) = self.may_parse_expression(n) {
            return Runner { labels: None, labels_expr: Some(expr), group: None };
        }

        if n.kind == Kind::Scalar || n.kind == Kind::Sequence {
            let labels = self.parse_string_or_string_sequence("runs-on", n, false, false);
            return Runner { labels, labels_expr: None, group: None };
        }

        let mut r = Runner::default();
        self.parse_section_mapping("runs-on", n, false, true, |p, e| match e.id.as_str() {
            "labels" => match p.may_parse_expression(&e.val) {
                Some(expr) => r.labels_expr = Some(expr),
                None => r.labels = p.parse_string_or_string_sequence("labels", &e.val, false, false),
            },
            "group" => r.group = Some(p.parse_string(&e.val, false)),
            _ => p.unexpected_key(&e.key, "runs-on", &["labels", "group"]),
        });

        r
    }

    fn parse_snapshot(&mut self, pos: Pos, n: &Node) -> Option<Snapshot> {
        match n.kind {
            Kind::Scalar => Some(Snapshot { image_name: Some(self.parse_string(n, false)), ..Default::default() }),
            Kind::Mapping => {
                let mut ret = Snapshot::default();
                // The Go version names this mapping the "on" section in its messages
                self.parse_section_mapping("on", n, false, true, |p, e| match e.id.as_str() {
                    "image-name" => ret.image_name = Some(p.parse_string(&e.val, false)),
                    "version" => ret.version = Some(p.parse_string(&e.val, false)),
                    "if" => ret.if_ = Some(p.parse_string(&e.val, false)),
                    _ => p.unexpected_key(&e.key, "snapshot", &["image-name", "version", "if"]),
                });
                if ret.image_name.is_none() {
                    self.error_at(pos, "\"snapshot\" section must have \"image-name\" configuration");
                }
                Some(ret)
            }
            _ => {
                let m =
                    format!("\"snapshot\" section value must be string or mapping but found {} node", n.kind.name());
                self.error(n, m);
                None
            }
        }
    }

    fn parse_job(&mut self, id: Str, n: &Node) -> Job {
        let mut ret = Job { pos: id.pos, id, ..Default::default() };
        let mut call = WorkflowCall::default();

        // Only the following keys are allowed on a reusable workflow call
        // https://docs.github.com/en/actions/using-workflows/reusing-workflows#supported-keywords-for-jobs-that-call-a-reusable-workflow
        //   - jobs.<job_id>.name
        //   - jobs.<job_id>.uses
        //   - jobs.<job_id>.with
        //   - jobs.<job_id>.with.<input_id>
        //   - jobs.<job_id>.secrets
        //   - jobs.<job_id>.secrets.<secret_id>
        //   - jobs.<job_id>.needs
        //   - jobs.<job_id>.if
        //   - jobs.<job_id>.permissions
        let mut steps_only_key: Option<Str> = None;
        let mut call_only_key: Option<Str> = None;

        let where_ = sprintf_q("%q job", &ret.id.value);
        self.parse_mapping(&where_, n, false, true, |p, e| {
            let (k, v) = (e.key, &e.val);
            match e.id.as_str() {
                "name" => ret.name = Some(p.parse_string(v, true)),
                "needs" => {
                    ret.needs = if v.kind == Kind::Scalar {
                        // needs: job1
                        Some(vec![p.parse_string(v, false)])
                    } else {
                        // needs: [job1, job2]
                        p.parse_string_sequence("needs", v, true, false)
                    };
                }
                "runs-on" => {
                    ret.runs_on = Some(p.parse_runs_on(v));
                    steps_only_key = Some(k);
                }
                "permissions" => ret.permissions = Some(p.parse_permissions(k.pos, v)),
                "cache-mode" => ret.cache_mode = Some(p.parse_cache_mode(v)),
                "environment" => {
                    ret.environment = Some(p.parse_environment(k.pos, v));
                    steps_only_key = Some(k);
                }
                "concurrency" => ret.concurrency = Some(p.parse_concurrency(k.pos, v)),
                "outputs" => {
                    ret.outputs = Some(p.parse_outputs(v));
                    steps_only_key = Some(k);
                }
                "env" => {
                    ret.env = Some(p.parse_env(v));
                    steps_only_key = Some(k);
                }
                "defaults" => {
                    ret.defaults = Some(p.parse_defaults(k.pos, v, true));
                    steps_only_key = Some(k);
                }
                "if" => ret.if_ = Some(p.parse_string(v, false)),
                "steps" => {
                    ret.steps = p.parse_steps("steps", v);
                    steps_only_key = Some(k);
                }
                "timeout-minutes" => {
                    ret.timeout_minutes = p.parse_timeout_minutes(v);
                    steps_only_key = Some(k);
                }
                "cancel-timeout-minutes" => {
                    // Accepted by the schema of the runner (job-factory) but not documented
                    ret.cancel_timeout_minutes = p.parse_float(v);
                    steps_only_key = Some(k);
                }
                "strategy" => ret.strategy = Some(p.parse_strategy(k.pos, v)),
                "continue-on-error" => {
                    ret.continue_on_error = p.parse_bool(v);
                    steps_only_key = Some(k);
                }
                "container" => {
                    ret.container = Some(p.parse_container("container", k.pos, v));
                    steps_only_key = Some(k);
                }
                "services" => {
                    ret.services = Some(p.parse_services(v));
                    steps_only_key = Some(k);
                }
                "uses" => {
                    call.uses = Some(p.parse_string(v, false));
                    call_only_key = Some(k);
                }
                "with" => {
                    let mut inputs = IndexMap::new();
                    p.parse_section_mapping("with", v, false, false, |p, e| {
                        let value = p.parse_string(&e.val, true);
                        inputs.insert(e.id, WorkflowCallInput { name: e.key, value });
                    });
                    call.inputs = Some(inputs);
                    call_only_key = Some(k);
                }
                "secrets" => {
                    if v.kind == Kind::Scalar {
                        // `secrets: inherit` special case
                        // https://docs.github.com/en/actions/using-workflows/workflow-syntax-for-github-actions#onworkflow_callsecretsinherit
                        if v.value == "inherit" {
                            call.inherit_secrets = true;
                            call.inherit_secrets_pos = Some(pos_at(v));
                        } else {
                            let m = format!(
                                "expected mapping node for secrets or \"inherit\" string node but found {} node",
                                go_quote(&v.value)
                            );
                            p.error(v, m);
                        }
                    } else {
                        let mut secrets = IndexMap::new();
                        p.parse_section_mapping("secrets", v, false, false, |p, e| {
                            let value = p.parse_string(&e.val, true);
                            secrets.insert(e.id, WorkflowCallSecret { name: e.key, value });
                        });
                        call.secrets = Some(secrets);
                    }
                    call_only_key = Some(k);
                }
                "snapshot" => ret.snapshot = p.parse_snapshot(k.pos, v),
                _ => p.unexpected_key(
                    &k,
                    "job",
                    &[
                        "name",
                        "needs",
                        "runs-on",
                        "permissions",
                        "cache-mode",
                        "environment",
                        "concurrency",
                        "outputs",
                        "env",
                        "defaults",
                        "if",
                        "steps",
                        "timeout-minutes",
                        "cancel-timeout-minutes",
                        "strategy",
                        "continue-on-error",
                        "container",
                        "services",
                        "uses",
                        "with",
                        "secrets",
                        "snapshot",
                    ],
                ),
            }
        });

        let id = &ret.id;
        if call.uses.is_some() {
            if let Some(k) = &steps_only_key {
                let m = format!(
                    "when a reusable workflow is called with \"uses\", {} is not available. only following keys are allowed: \"name\", \"uses\", \"with\", \"secrets\", \"needs\", \"if\", \"permissions\", and \"cache-mode\" in job {}",
                    go_quote(&k.value),
                    go_quote(&id.value)
                );
                self.error_at(k.pos, m);
            } else {
                ret.workflow_call = Some(call);
            }
        } else {
            // When not a reusable workflow call
            let mut errs = Vec::new();
            if ret.steps.is_none() {
                errs.push((id.pos, format!("\"steps\" section is missing in job {}", go_quote(&id.value))));
            }
            if ret.runs_on.is_none() {
                errs.push((id.pos, format!("\"runs-on\" section is missing in job {}", go_quote(&id.value))));
            }
            if let Some(k) = &call_only_key {
                let m = format!(
                    "{} is only available for a reusable workflow call with \"uses\" but \"uses\" is not found in job {}",
                    go_quote(&k.value),
                    go_quote(&id.value)
                );
                errs.push((k.pos, m));
            }
            for (pos, m) in errs {
                self.error_at(pos, m);
            }
        }

        ret
    }

    fn parse_jobs(&mut self, n: &Node) -> IndexMap<String, Job> {
        let mut ret = IndexMap::new();
        self.parse_section_mapping("jobs", n, false, false, |p, e| {
            let job = p.parse_job(e.key, &e.val);
            ret.insert(e.id, job);
        });
        ret
    }

    fn parse(&mut self, doc: &Document) -> Workflow {
        self.resolve_aliases(doc);

        let mut w = Workflow::default();
        let n = &doc.root;
        let pos = Pos::new(n.line.max(1), n.column.max(1));

        let Some(root) = n.content.first() else {
            self.error_at(pos, "workflow is empty");
            return w;
        };

        self.parse_section_mapping("workflow", root, false, true, |p, e| {
            let (k, v) = (e.key, &e.val);
            match e.id.as_str() {
                "name" => w.name = Some(p.parse_string(v, true)),
                "description" => w.description = Some(p.parse_string(v, true)),
                "on" => w.on = p.parse_events(v),
                "permissions" => w.permissions = Some(p.parse_permissions(k.pos, v)),
                "cache-mode" => w.cache_mode = Some(p.parse_cache_mode(v)),
                "env" => w.env = Some(p.parse_env(v)),
                "defaults" => w.defaults = Some(p.parse_defaults(k.pos, v, false)),
                "concurrency" => w.concurrency = Some(p.parse_concurrency(k.pos, v)),
                "jobs" => w.jobs = Some(p.parse_jobs(v)),
                "run-name" => w.run_name = Some(p.parse_string(v, false)),
                _ => p.unexpected_key(
                    &k,
                    "workflow",
                    &[
                        "name",
                        "description",
                        "run-name",
                        "on",
                        "permissions",
                        "cache-mode",
                        "env",
                        "defaults",
                        "concurrency",
                        "jobs",
                    ],
                ),
            }
        });

        if w.on.is_none() {
            self.error_at(pos, "\"on\" section is missing in workflow");
        }
        if w.jobs.is_none() {
            self.error_at(pos, "\"jobs\" section is missing in workflow");
        }

        w
    }
}

/// A `${{ }}` expression whose value is a literal (`constantNode` in expr_literal.go).
enum Constant {
    Str(String),
    Bool(bool),
}

/// The literal of a string which is one `${{ }}` expression of a literal, such as `${{ 'max' }}` or `${{ true }}`.
///
/// TODO: use the expression parser of src/expr when it is ported. This reads the literals only: a string literal or
/// a `true`/`false` keyword in parentheses or not, which are what `constantNode` accepts.
fn constant_node(s: &Str) -> Option<Constant> {
    if !s.is_expression_assigned() {
        return None;
    }
    let v = &s.value;
    let start = v.find("${{")? + 3;
    let b = &v.as_bytes()[start..];
    let mut i = 0;
    let skip_ws = |i: &mut usize| {
        while *i < b.len() && matches!(b[*i], b' ' | b'\t' | b'\n' | b'\r') {
            *i += 1;
        }
    };
    let mut parens = 0;
    loop {
        skip_ws(&mut i);
        if b.get(i) == Some(&b'(') {
            parens += 1;
            i += 1;
        } else {
            break;
        }
    }
    let lit = if b.get(i) == Some(&b'\'') {
        i += 1;
        let mut out = Vec::new();
        loop {
            match b.get(i)? {
                b'\'' if b.get(i + 1) == Some(&b'\'') => {
                    out.push(b'\'');
                    i += 2;
                }
                b'\'' => {
                    i += 1;
                    break;
                }
                c => {
                    out.push(*c);
                    i += 1;
                }
            }
        }
        Constant::Str(String::from_utf8(out).ok()?)
    } else {
        let ident_len = b[i..].iter().take_while(|c| c.is_ascii_alphanumeric() || **c == b'_' || **c == b'-').count();
        let lit = match &b[i..i + ident_len] {
            b"true" => Constant::Bool(true),
            b"false" => Constant::Bool(false),
            _ => return None,
        };
        i += ident_len;
        lit
    };
    for _ in 0..parens {
        skip_ws(&mut i);
        if b.get(i) != Some(&b')') {
            return None;
        }
        i += 1;
    }
    skip_ws(&mut i);
    if !b[i..].starts_with(b"}}") {
        return None;
    }
    Some(lit)
}

/// The value of the string when it is known without evaluating anything: a string without expressions, or one
/// expression which is a string literal (`${{ 'max' }}`).
fn literal_string(s: Option<&Str>) -> Option<String> {
    let s = s?;
    if !s.contains_expression() {
        return Some(s.value.clone());
    }
    match constant_node(s)? {
        Constant::Str(v) => Some(v),
        Constant::Bool(_) => None,
    }
}

/// Whether the boolean is known to be true without evaluating anything: `true` or `${{ true }}`.
fn literal_true(b: Option<&Bool>) -> bool {
    let Some(b) = b else { return false };
    match &b.expression {
        None => b.value,
        Some(e) => matches!(constant_node(e), Some(Constant::Bool(true))),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn errors(src: &str) -> Vec<String> {
        let (_, errs) = parse(src);
        let mut errs = errs;
        errs.sort_by(jactionlint_core::error::compare);
        errs.iter().map(|e| format!("{}:{}: {} [{}]", e.line, e.column, e.message, e.id)).collect()
    }

    #[test]
    fn duplicate_case_insensitive_keys() {
        let src = "on: push\njobs:\n  test:\n    runs-on: ubuntu-latest\n    env:\n      FOO: a\n      foo: b\n    steps:\n      - run: echo\n  TEST:\n    runs-on: ubuntu-latest\n    steps:\n      - run: echo\n";
        assert_eq!(
            errors(src),
            [
                "7:7: key \"foo\" is duplicated in \"env\" section. previously defined at line 6, column 7. note that this key is case insensitive [duplicate-key]",
                "10:3: key \"TEST\" is duplicated in \"jobs\" section. previously defined at line 3, column 3. note that this key is case insensitive [duplicate-key]",
            ]
        );
        // The keys of a step are case sensitive
        let src =
            "on: push\njobs:\n  test:\n    runs-on: ubuntu-latest\n    steps:\n      - run: echo\n        run: echo\n";
        assert_eq!(
            errors(src),
            [
                "7:9: key \"run\" is duplicated in element of \"steps\" section. previously defined at line 6, column 9 [duplicate-key]"
            ]
        );
    }

    #[test]
    fn insert_directive() {
        let src = "on: push\njobs:\n  test:\n    runs-on: ubuntu-latest\n    env:\n      ${{ insert }}: ${{ matrix.env }}\n      ${{insert}}:\n        FOO: bar\n    steps:\n      - uses: actions/checkout@v4\n        with:\n          ${{ insert }}: ${{ matrix.with }}\n          ${{ insert }}: plain\n";
        let (w, errs) = parse(src);
        let errs: Vec<String> = errs.iter().map(|e| format!("{}:{}: {}", e.line, e.column, e.message)).collect();
        assert_eq!(
            errs,
            [
                "13:26: expecting a single ${{...}} expression or mapping value for \"${{ insert }}\" key, but found plain text node"
            ]
        );
        let job = &w.unwrap().jobs.unwrap()["test"];
        let env = job.env.as_ref().unwrap();
        assert_eq!(env.inserts.len(), 1);
        assert_eq!(env.inserts[0].value, "${{ matrix.env }}");
        assert!(env.vars.as_ref().unwrap().contains_key("foo"));
        assert!(env.dynamic());
        let Some(Exec::Action(a)) = &job.steps.as_ref().unwrap()[0].exec else { panic!("not an action") };
        assert_eq!(a.input_inserts.len(), 1);
        assert!(a.inputs_unknown());
    }

    #[test]
    fn merge_key() {
        let src = "on: push\njobs:\n  test:\n    runs-on: ubuntu-latest\n    env: &e\n      A: b\n    steps:\n      - run: echo\n        env:\n          <<: *e\n          C: d\n";
        assert_eq!(errors(src), ["10:11: GitHub Actions does not support YAML merge key \"<<\" [merge-key]"]);
    }

    #[test]
    fn recursive_alias_and_unused_anchor() {
        let src = "on: &unused push\njobs:\n  test: &job\n    runs-on: ubuntu-latest\n    steps:\n      - run: echo\n        env: *job\n";
        assert_eq!(
            errors(src),
            [
                "1:5: anchor \"unused\" is defined but not used [unused-anchor]",
                "7:14: \"env\" section is alias node but mapping node is expected [workflow-syntax]",
                "7:14: recursive alias \"job\" is found. anchor was declared at line 3, column 9 [recursive-alias]",
            ]
        );
    }

    #[test]
    fn number_errors() {
        let src = "on: push\njobs:\n  test:\n    runs-on: ubuntu-latest\n    timeout-minutes: 0x1F\n    strategy:\n      max-parallel: 1_000\n    steps:\n      - run: echo\n        timeout-minutes: -1000000\n  test2:\n    runs-on: ubuntu-latest\n    timeout-minutes: 1e400\n    strategy:\n      max-parallel: 9223372036854775808\n    steps:\n      - run: echo\n        timeout-minutes: abc\n";
        assert_eq!(
            errors(src),
            [
                "5:22: invalid float value: \"0x1F\": strconv.ParseFloat: parsing \"0x1F\": invalid syntax [workflow-syntax]",
                "7:21: invalid integer value: \"1_000\": strconv.Atoi: parsing \"1_000\": invalid syntax [workflow-syntax]",
                "10:26: value at \"timeout-minutes\" must be greater than zero: -1e+06 [workflow-syntax]",
                // yaml.v4 resolves 1e400, out of range, as a string
                "13:22: expecting a single ${{...}} expression or float number literal, but found plain text node [workflow-syntax]",
                "15:21: invalid integer value: \"9223372036854775808\": strconv.Atoi: parsing \"9223372036854775808\": value out of range [workflow-syntax]",
                "18:26: expecting a single ${{...}} expression or float number literal, but found plain text node [workflow-syntax]",
            ]
        );
    }

    #[test]
    fn empty_job_id_keeps_the_format_like_go() {
        let src = "on: push\njobs:\n  '':\n";
        assert!(
            errors(src).contains(
                &"3:6: %q job should not be empty. please remove this section if it's unnecessary [workflow-syntax]"
                    .to_string()
            ),
            "{:?}",
            errors(src)
        );
    }

    #[test]
    fn queue_literals() {
        let src = "on: push\nconcurrency:\n  group: g\n  queue: ${{ ('max') }}\n  cancel-in-progress: ${{ true }}\njobs:\n  test:\n    runs-on: ubuntu-latest\n    concurrency:\n      group: g\n      queue: ${{ 'it''s' }}\n    steps:\n      - run: echo\n";
        assert_eq!(
            errors(src),
            [
                "4:10: \"queue: max\" cannot be combined with \"cancel-in-progress: true\" in \"concurrency\" section [workflow-syntax]",
                "11:14: invalid value \"it's\" for \"queue\" in \"concurrency\" section. valid values are \"max\" and \"single\" [workflow-syntax]",
            ]
        );
    }
}
