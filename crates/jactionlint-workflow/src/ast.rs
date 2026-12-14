//! The syntax tree of a workflow file, as ast.go.
//!
//! The maps whose keys are case insensitive in GitHub Actions (job IDs, inputs, environment variables, ...) are
//! keyed by the lowercased name, like the Go maps. They are `IndexMap`s, which keep the order of the source.

use std::fmt;

use indexmap::IndexMap;

use jactionlint_core::gofmt::go_quote;

/// A position in the file (`Pos` in ast.go).
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash, Default)]
pub struct Pos {
    /// 1-based line.
    pub line: usize,
    /// 1-based column, in characters.
    pub col: usize,
}

impl Pos {
    pub fn new(line: usize, col: usize) -> Pos {
        Pos { line, col }
    }

    /// Whether the position is before the other one. Equal positions are not.
    pub fn is_before(&self, other: &Pos) -> bool {
        (self.line, self.col) < (other.line, other.col)
    }
}

impl fmt::Display for Pos {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "line {}, column {}", self.line, self.col)
    }
}

/// A string value of the YAML file with its position (`String` in ast.go). It is called `Str` so that it does not
/// shadow `std::string::String`.
///
/// The Go type also caches the parsed expressions (`exprs`), the analysis of the value as a script (`script`) and the
/// source to map offsets of the value to positions (`src`). They will come with the rules which need them.
#[derive(Debug, Clone, PartialEq, Default)]
pub struct Str {
    /// The value, as the YAML parser decoded it.
    pub value: String,
    /// The string is quoted with ' or " in the source.
    pub quoted: bool,
    pub pos: Pos,
    /// The string is a literal block (`|`), which keeps the newlines and the indentation.
    pub literal: bool,
    /// The number of spaces which the YAML parser stripped from each content line of a literal block. 0 when it is
    /// unknown or the string is not a literal block.
    pub indent: usize,
}

impl Str {
    /// Whether the value contains a `${{ }}` placeholder.
    pub fn contains_expression(&self) -> bool {
        contains_expression(&self.value)
    }

    /// Whether one expression is assigned to the string, such as `${{ matrix.os }}`.
    pub fn is_expression_assigned(&self) -> bool {
        is_expr_assigned(&self.value)
    }
}

/// Whether the string contains a `${{ }}` placeholder (`ContainsExpression` in ast.go).
pub fn contains_expression(s: &str) -> bool {
    // strings.Index returns -1 when "}}" is missing, so `i < -1` is false
    match (s.find("${{"), s.find("}}")) {
        (Some(i), Some(j)) => i < j,
        _ => false,
    }
}

/// Whether the string is one `${{ }}` expression (`isExprAssigned` in ast.go).
pub fn is_expr_assigned(s: &str) -> bool {
    let v = s.trim_matches(go_space);
    // Do not check that "}}" occurs once because it might appear in a JSON string:
    //   if: ${{ env.foo == '{"foo": {"bar": true}}' }}
    v.starts_with("${{") && v.ends_with("}}") && v.matches("${{").count() == 1
}

/// The white space of `strings.TrimSpace` in Go (`unicode.IsSpace`).
pub(crate) fn go_space(c: char) -> bool {
    matches!(c, '\t' | '\n' | '\u{0b}' | '\u{0c}' | '\r' | ' ' | '\u{85}' | '\u{a0}')
        || (c > '\u{ff}' && c.is_whitespace())
}

/// A boolean value with its position.
#[derive(Debug, Clone, PartialEq, Default)]
pub struct Bool {
    pub value: bool,
    /// Set when the value is a `${{ }}` expression.
    pub expression: Option<Str>,
    pub pos: Pos,
}

impl fmt::Display for Bool {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match &self.expression {
            Some(e) => f.write_str(&e.value),
            None => f.write_str(if self.value { "true" } else { "false" }),
        }
    }
}

/// An integer value with its position.
#[derive(Debug, Clone, PartialEq, Default)]
pub struct Int {
    pub value: i64,
    /// Set when the value is a `${{ }}` expression.
    pub expression: Option<Str>,
    pub pos: Pos,
}

/// A float value with its position.
#[derive(Debug, Clone, PartialEq, Default)]
pub struct Float {
    pub value: f64,
    /// Set when the value is a `${{ }}` expression.
    pub expression: Option<Str>,
    pub pos: Pos,
}

/// A filter of a webhook event, such as `branches` or `paths-ignore`.
#[derive(Debug, Clone, PartialEq)]
pub struct WebhookEventFilter {
    /// The name of the filter, such as `branches`.
    pub name: Str,
    pub values: Vec<Str>,
}

impl WebhookEventFilter {
    pub fn is_empty(&self) -> bool {
        self.values.is_empty()
    }
}

/// An event of a webhook, such as `push` or `pull_request`.
#[derive(Debug, Clone, PartialEq)]
pub struct WebhookEvent {
    /// The name of the event.
    pub hook: Str,
    /// The activity types which trigger the workflow. `None` when `types` is omitted.
    pub types: Option<Vec<Str>>,
    pub branches: Option<WebhookEventFilter>,
    pub branches_ignore: Option<WebhookEventFilter>,
    pub tags: Option<WebhookEventFilter>,
    pub tags_ignore: Option<WebhookEventFilter>,
    pub paths: Option<WebhookEventFilter>,
    pub paths_ignore: Option<WebhookEventFilter>,
    /// The names of the workflows of a `workflow_run` event.
    pub workflows: Option<Vec<Str>>,
    pub pos: Pos,
}

/// One entry of a `schedule` event.
#[derive(Debug, Clone, PartialEq, Default)]
pub struct ScheduleEntry {
    pub cron: Option<Str>,
    /// The IANA time zone of the schedule.
    pub timezone: Option<Str>,
}

#[derive(Debug, Clone, PartialEq)]
pub struct ScheduledEvent {
    pub schedules: Vec<ScheduleEntry>,
    pub pos: Pos,
}

/// The type of an input of a `workflow_dispatch` event.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum WorkflowDispatchEventInputType {
    /// No type is given.
    #[default]
    None,
    String,
    Number,
    Boolean,
    Choice,
    Environment,
}

/// An input of a `workflow_dispatch` event.
#[derive(Debug, Clone, PartialEq)]
pub struct DispatchInput {
    pub name: Str,
    pub description: Option<Str>,
    pub required: Option<Bool>,
    pub default: Option<Str>,
    pub ty: WorkflowDispatchEventInputType,
    /// The options of a `choice` input.
    pub options: Option<Vec<Str>>,
}

#[derive(Debug, Clone, PartialEq)]
pub struct WorkflowDispatchEvent {
    /// The inputs by their lowercased names. `None` when `inputs` is omitted.
    pub inputs: Option<IndexMap<String, DispatchInput>>,
    pub pos: Pos,
}

#[derive(Debug, Clone, PartialEq)]
pub struct RepositoryDispatchEvent {
    /// The types which trigger the workflow. `None` when omitted, then all types do.
    pub types: Option<Vec<Str>>,
    pub pos: Pos,
}

/// The type of an input of a `workflow_call` event.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum WorkflowCallEventInputType {
    /// The type is missing or invalid.
    #[default]
    Invalid,
    Boolean,
    Number,
    String,
}

/// An input of a `workflow_call` event.
#[derive(Debug, Clone, PartialEq)]
pub struct WorkflowCallEventInput {
    pub name: Str,
    pub description: Option<Str>,
    /// `None` means no default value.
    pub default: Option<Str>,
    /// `None` when `required` is not given, which means not required.
    pub required: Option<Bool>,
    pub ty: WorkflowCallEventInputType,
    /// The lowercased name, since input names are case insensitive.
    pub id: String,
}

impl WorkflowCallEventInput {
    pub fn is_required(&self) -> bool {
        self.required.as_ref().is_some_and(|r| r.value)
    }
}

/// A secret of a `workflow_call` event.
#[derive(Debug, Clone, PartialEq)]
pub struct WorkflowCallEventSecret {
    pub name: Str,
    pub description: Option<Str>,
    /// `None` means optional.
    pub required: Option<Bool>,
}

/// An output of a `workflow_call` event.
#[derive(Debug, Clone, PartialEq)]
pub struct WorkflowCallEventOutput {
    pub name: Str,
    pub description: Option<Str>,
    /// The expression of the value.
    pub value: Option<Str>,
}

#[derive(Debug, Clone, PartialEq)]
pub struct WorkflowCallEvent {
    /// The inputs in the order of the source, which matters when checking their default values. `None` when
    /// `inputs` is omitted.
    pub inputs: Option<Vec<WorkflowCallEventInput>>,
    /// The secrets by their lowercased names. `None` when `secrets` is omitted.
    pub secrets: Option<IndexMap<String, WorkflowCallEventSecret>>,
    /// The outputs by their lowercased names. `None` when `outputs` is omitted.
    pub outputs: Option<IndexMap<String, WorkflowCallEventOutput>>,
    pub pos: Pos,
}

#[derive(Debug, Clone, PartialEq)]
pub struct ImageVersionEvent {
    /// The activity types: created, ready or deleted.
    pub types: Option<Vec<Str>>,
    /// The names which match the created image names.
    pub names: Option<Vec<Str>>,
    /// The names which match the created image versions. Glob patterns are available.
    pub versions: Option<Vec<Str>>,
    pub pos: Pos,
}

/// An event which triggers the workflow (`Event` in ast.go).
#[derive(Debug, Clone, PartialEq)]
pub enum Event {
    Webhook(Box<WebhookEvent>),
    Schedule(ScheduledEvent),
    WorkflowDispatch(WorkflowDispatchEvent),
    RepositoryDispatch(RepositoryDispatchEvent),
    WorkflowCall(WorkflowCallEvent),
    ImageVersion(ImageVersionEvent),
}

impl Event {
    /// The name of the event which triggers the workflow.
    pub fn event_name(&self) -> &str {
        match self {
            Event::Webhook(e) => &e.hook.value,
            Event::Schedule(_) => "schedule",
            Event::WorkflowDispatch(_) => "workflow_dispatch",
            Event::RepositoryDispatch(_) => "repository_dispatch",
            Event::WorkflowCall(_) => "workflow_call",
            Event::ImageVersion(_) => "image_version",
        }
    }

    pub fn pos(&self) -> Pos {
        match self {
            Event::Webhook(e) => e.pos,
            Event::Schedule(e) => e.pos,
            Event::WorkflowDispatch(e) => e.pos,
            Event::RepositoryDispatch(e) => e.pos,
            Event::WorkflowCall(e) => e.pos,
            Event::ImageVersion(e) => e.pos,
        }
    }
}

/// The permission of one scope, such as `issues: write`.
#[derive(Debug, Clone, PartialEq)]
pub struct PermissionScope {
    pub name: Str,
    pub value: Str,
}

#[derive(Debug, Clone, PartialEq)]
pub struct Permissions {
    /// The permission of all the scopes at once, such as `read-all`.
    pub all: Option<Str>,
    /// The scopes by their lowercased names. `None` when `all` is set.
    pub scopes: Option<IndexMap<String, PermissionScope>>,
    pub pos: Pos,
}

#[derive(Debug, Clone, PartialEq)]
pub struct DefaultsRun {
    /// The shell. When the section is one expression, it is that expression.
    pub shell: Option<Str>,
    /// The working directory. When the section is one expression, it is that expression.
    pub working_directory: Option<Str>,
    /// The expression of a section written as one expression, such as `run: ${{ fromJSON(vars.RUN) }}`. It is allowed
    /// in the defaults of a job only.
    pub expression: Option<Str>,
    pub pos: Pos,
}

#[derive(Debug, Clone, PartialEq)]
pub struct Defaults {
    pub run: Option<DefaultsRun>,
    pub pos: Pos,
}

#[derive(Debug, Clone, PartialEq)]
pub struct Concurrency {
    /// The name of the concurrency group.
    pub group: Option<Str>,
    pub cancel_in_progress: Option<Bool>,
    /// The queue strategy of the pending runs: "single" (the default) or "max".
    pub queue: Option<Str>,
    /// The concurrency is a plain group name (`concurrency: my-group`), which cannot cancel runs in progress. It is
    /// false for `concurrency: ${{ ... }}` (see `expression`).
    pub bare: bool,
    /// The expression of a concurrency written as one expression, which can evaluate to a group name or to a
    /// mapping. `group` is the same expression.
    pub expression: Option<Str>,
    pub pos: Pos,
}

#[derive(Debug, Clone, PartialEq)]
pub struct Environment {
    pub name: Option<Str>,
    /// The expression of an environment written as one expression, such as `environment: ${{ matrix.env }}`.
    /// `name` is the same expression.
    pub expression: Option<Str>,
    pub url: Option<Str>,
    /// Whether GitHub creates a deployment for the job.
    pub deployment: Option<Bool>,
    pub pos: Pos,
}

/// A step which runs a shell script.
#[derive(Debug, Clone, PartialEq)]
pub struct ExecRun {
    pub run: Option<Str>,
    pub shell: Option<Str>,
    pub working_directory: Option<Str>,
    /// The position of the `run` key.
    pub run_pos: Option<Pos>,
}

/// An input of an action in the `with` section.
#[derive(Debug, Clone, PartialEq)]
pub struct Input {
    pub name: Str,
    pub value: Str,
}

/// A step which runs an action.
#[derive(Debug, Clone, PartialEq, Default)]
pub struct ExecAction {
    pub uses: Option<Str>,
    /// The inputs by their lowercased names. `None` when there is no `with` section. It is empty when the section
    /// is one expression (see `inputs_expression`).
    pub inputs: Option<IndexMap<String, Input>>,
    /// The expression of a `with` section written as one expression. The inputs of the step are unknown then.
    pub inputs_expression: Option<Str>,
    /// The values of the `${{ insert }}` keys of the `with` section, each an expression which evaluates to a
    /// mapping of more inputs.
    pub input_inserts: Vec<Str>,
    /// The `entrypoint` input of a `docker://` action.
    pub entrypoint: Option<Str>,
    /// The `args` input of a `docker://` action.
    pub args: Option<Str>,
}

impl ExecAction {
    /// Whether the inputs are not all known from the source: a rule which reports a missing input must skip the step.
    pub fn inputs_unknown(&self) -> bool {
        self.inputs_expression.is_some() || !self.input_inserts.is_empty()
    }
}

/// A `wait` or `wait-all` step, which waits for background steps.
#[derive(Debug, Clone, PartialEq, Default)]
pub struct ExecWait {
    /// The IDs of the background steps to wait for. `None` for `wait-all`.
    pub names: Option<Vec<Str>>,
    /// The step waits for all the background steps (`wait-all`).
    pub all: bool,
    /// The position of the `wait-all` key.
    pub all_pos: Option<Pos>,
}

/// A `cancel` step, which cancels a background step.
#[derive(Debug, Clone, PartialEq, Default)]
pub struct ExecCancel {
    pub name: Option<Str>,
}

/// A `parallel` step, which runs a group of steps in parallel.
#[derive(Debug, Clone, PartialEq, Default)]
pub struct ExecParallel {
    pub steps: Option<Vec<Step>>,
}

/// How a step is executed (`Exec` in ast.go).
#[derive(Debug, Clone, PartialEq)]
pub enum Exec {
    Action(ExecAction),
    Run(ExecRun),
    Wait(ExecWait),
    Cancel(ExecCancel),
    Parallel(ExecParallel),
}

/// The kind of a raw YAML value.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum RawYamlValueKind {
    Object,
    Array,
    String,
}

/// A value of a matrix, which can be any YAML value (`RawYAMLValue` in ast.go).
#[derive(Debug, Clone)]
pub enum RawYamlValue {
    /// A mapping. The keys are lowercased since they are case insensitive.
    Object {
        props: IndexMap<String, RawYamlValue>,
        pos: Pos,
    },
    Array {
        elems: Vec<RawYamlValue>,
        pos: Pos,
    },
    String {
        value: String,
        /// The YAML parser resolved the scalar with the `!!str` tag: it is quoted, a block scalar or explicitly
        /// tagged. It is a string even when its value looks like a number, a boolean or null.
        string_tag: bool,
        pos: Pos,
        /// The scalar as the parser reads every other string, with its quoting and indentation.
        str: Option<Box<Str>>,
    },
}

impl RawYamlValue {
    pub fn kind(&self) -> RawYamlValueKind {
        match self {
            RawYamlValue::Object { .. } => RawYamlValueKind::Object,
            RawYamlValue::Array { .. } => RawYamlValueKind::Array,
            RawYamlValue::String { .. } => RawYamlValueKind::String,
        }
    }

    /// The start of the value in the source.
    pub fn pos(&self) -> Pos {
        match self {
            RawYamlValue::Object { pos, .. } | RawYamlValue::Array { pos, .. } | RawYamlValue::String { pos, .. } => {
                *pos
            }
        }
    }
}

impl PartialEq for RawYamlValue {
    /// `Equals` in ast.go: the positions do not matter, and neither do the tags of strings.
    fn eq(&self, other: &RawYamlValue) -> bool {
        match (self, other) {
            (RawYamlValue::Object { props: a, .. }, RawYamlValue::Object { props: b, .. }) => {
                a.len() == b.len() && a.iter().all(|(k, v)| b.get(k).is_some_and(|w| v == w))
            }
            (RawYamlValue::Array { elems: a, .. }, RawYamlValue::Array { elems: b, .. }) => a == b,
            (RawYamlValue::String { value: a, .. }, RawYamlValue::String { value: b, .. }) => a == b,
            _ => false,
        }
    }
}

impl fmt::Display for RawYamlValue {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            RawYamlValue::Object { props, .. } => {
                let mut qs: Vec<String> = props.iter().map(|(n, p)| format!("{}: {p}", go_quote(n))).collect();
                qs.sort();
                write!(f, "{{{}}}", qs.join(", "))
            }
            RawYamlValue::Array { elems, .. } => {
                f.write_str("[")?;
                for (i, e) in elems.iter().enumerate() {
                    if i > 0 {
                        f.write_str(", ")?;
                    }
                    write!(f, "{e}")?;
                }
                f.write_str("]")
            }
            RawYamlValue::String { value, .. } => f.write_str(&go_quote(value)),
        }
    }
}

/// One row of a matrix: a name and the values it takes.
#[derive(Debug, Clone, PartialEq)]
pub struct MatrixRow {
    /// `None` when the row is an expression.
    pub name: Option<Str>,
    pub values: Vec<RawYamlValue>,
    /// Set when the row is a `${{ }}` expression.
    pub expression: Option<Str>,
}

/// The value which a combination selects for a row.
#[derive(Debug, Clone, PartialEq)]
pub struct MatrixAssign {
    pub key: Str,
    pub value: RawYamlValue,
}

/// One combination of `include` or `exclude`.
#[derive(Debug, Clone, PartialEq, Default)]
pub struct MatrixCombination {
    /// The assignments by their lowercased keys. `None` when the combination is an expression.
    pub assigns: Option<IndexMap<String, MatrixAssign>>,
    /// Set when the combination is a `${{ }}` expression.
    pub expression: Option<Str>,
}

/// The `include` or `exclude` section of a matrix.
#[derive(Debug, Clone, PartialEq, Default)]
pub struct MatrixCombinations {
    pub combinations: Vec<MatrixCombination>,
    /// Set when the section is a `${{ }}` expression.
    pub expression: Option<Str>,
}

impl MatrixCombinations {
    /// Whether the section or one of its combinations is an expression.
    pub fn contains_expression(&self) -> bool {
        self.expression.is_some() || self.combinations.iter().any(|c| c.expression.is_some())
    }
}

#[derive(Debug, Clone, PartialEq, Default)]
pub struct Matrix {
    /// The rows by their lowercased names. `None` when the matrix is an expression.
    pub rows: Option<IndexMap<String, MatrixRow>>,
    pub include: Option<MatrixCombinations>,
    pub exclude: Option<MatrixCombinations>,
    /// Set when the matrix is a `${{ }}` expression.
    pub expression: Option<Str>,
    pub pos: Pos,
}

#[derive(Debug, Clone, PartialEq)]
pub struct Strategy {
    /// The matrix. When the strategy is one expression, it is a matrix with the same expression, so that rules
    /// treat the matrix as unknown.
    pub matrix: Option<Matrix>,
    /// The expression of a strategy written as one expression.
    pub expression: Option<Str>,
    pub fail_fast: Option<Bool>,
    pub max_parallel: Option<Int>,
    pub pos: Pos,
}

/// An environment variable.
#[derive(Debug, Clone, PartialEq)]
pub struct EnvVar {
    pub name: Str,
    pub value: Str,
}

/// A set of environment variables.
#[derive(Debug, Clone, PartialEq, Default)]
pub struct Env {
    /// The variables by their lowercased names. `None` when the section is an expression.
    pub vars: Option<IndexMap<String, EnvVar>>,
    /// Set when the section is a `${{ }}` expression.
    pub expression: Option<Str>,
    /// The values of the `${{ insert }}` keys, each an expression which evaluates to a mapping of more variables.
    pub inserts: Vec<Str>,
}

impl Env {
    /// Whether the variables are not all known from the source.
    pub fn dynamic(&self) -> bool {
        self.expression.is_some() || !self.inserts.is_empty()
    }
}

#[derive(Debug, Clone, PartialEq, Default)]
pub struct Step {
    pub id: Option<Str>,
    pub if_: Option<Str>,
    pub name: Option<Str>,
    /// `None` when the step neither runs a script nor an action (an error of the parser).
    pub exec: Option<Exec>,
    pub env: Option<Env>,
    pub continue_on_error: Option<Bool>,
    pub timeout_minutes: Option<Float>,
    /// The step runs in the background and the job continues with the next step.
    pub background: Option<Bool>,
    pub pos: Pos,
    /// The position of the `timeout-minutes` key.
    pub(crate) timeout_key: Option<Pos>,
}

#[derive(Debug, Clone, PartialEq)]
pub struct Credentials {
    pub username: Option<Str>,
    pub password: Option<Str>,
    /// Set when the section is a `${{ }}` expression.
    pub expression: Option<Str>,
    pub pos: Pos,
}

#[derive(Debug, Clone, PartialEq)]
pub struct Container {
    /// The image. When the container is one expression, it is that expression.
    pub image: Option<Str>,
    /// The expression of a container written as one value which is an image name or a whole configuration.
    pub expression: Option<Str>,
    pub credentials: Option<Credentials>,
    pub env: Option<Env>,
    pub ports: Option<Vec<Str>>,
    /// The expression of a `ports` section written as one expression.
    pub ports_expression: Option<Str>,
    pub volumes: Option<Vec<Str>>,
    /// The expression of a `volumes` section written as one expression.
    pub volumes_expression: Option<Str>,
    pub options: Option<Str>,
    /// The command of a service container.
    pub command: Option<Str>,
    /// The entrypoint of a service container.
    pub entrypoint: Option<Str>,
    pub pos: Pos,
}

#[derive(Debug, Clone, PartialEq)]
pub struct Service {
    pub name: Str,
    pub container: Container,
}

#[derive(Debug, Clone, PartialEq)]
pub struct Services {
    /// The services by their lowercased IDs. `None` when the section is an expression.
    pub value: Option<IndexMap<String, Service>>,
    /// Set when the section is a `${{ }}` expression.
    pub expression: Option<Str>,
    pub pos: Pos,
}

/// An output of a job.
#[derive(Debug, Clone, PartialEq)]
pub struct Output {
    pub name: Str,
    pub value: Str,
}

/// The `runs-on` section.
#[derive(Debug, Clone, PartialEq, Default)]
pub struct Runner {
    /// The labels which select a runner.
    pub labels: Option<Vec<Str>>,
    /// Set when the labels are a `${{ }}` expression.
    pub labels_expr: Option<Str>,
    /// The group of runners.
    pub group: Option<Str>,
}

/// An input of a reusable workflow call.
#[derive(Debug, Clone, PartialEq)]
pub struct WorkflowCallInput {
    pub name: Str,
    pub value: Str,
}

/// A secret of a reusable workflow call.
#[derive(Debug, Clone, PartialEq)]
pub struct WorkflowCallSecret {
    pub name: Str,
    pub value: Str,
}

/// The call of a reusable workflow by a job (`jobs.<job_id>.uses`).
#[derive(Debug, Clone, PartialEq, Default)]
pub struct WorkflowCall {
    pub uses: Option<Str>,
    /// The inputs of `with` by their lowercased names.
    pub inputs: Option<IndexMap<String, WorkflowCallInput>>,
    /// The secrets of `secrets` by their lowercased names.
    pub secrets: Option<IndexMap<String, WorkflowCallSecret>>,
    /// `secrets: inherit` is given. `secrets` is `None` then.
    pub inherit_secrets: bool,
    /// The position of the `inherit` value.
    pub inherit_secrets_pos: Option<Pos>,
}

/// The custom image snapshot of a job.
#[derive(Debug, Clone, PartialEq, Default)]
pub struct Snapshot {
    pub image_name: Option<Str>,
    pub version: Option<Str>,
    pub if_: Option<Str>,
}

#[derive(Debug, Clone, PartialEq, Default)]
pub struct Job {
    /// The ID of the job, the key of its mapping.
    pub id: Str,
    pub name: Option<Str>,
    pub needs: Option<Vec<Str>>,
    pub runs_on: Option<Runner>,
    pub permissions: Option<Permissions>,
    pub cache_mode: Option<Str>,
    pub environment: Option<Environment>,
    pub concurrency: Option<Concurrency>,
    /// The outputs by their lowercased names.
    pub outputs: Option<IndexMap<String, Output>>,
    pub env: Option<Env>,
    pub defaults: Option<Defaults>,
    pub if_: Option<Str>,
    pub steps: Option<Vec<Step>>,
    pub timeout_minutes: Option<Float>,
    /// Accepted by the schema of the runner but not documented yet.
    pub cancel_timeout_minutes: Option<Float>,
    pub strategy: Option<Strategy>,
    pub continue_on_error: Option<Bool>,
    pub container: Option<Container>,
    pub services: Option<Services>,
    pub workflow_call: Option<WorkflowCall>,
    pub snapshot: Option<Snapshot>,
    /// The synthetic job which holds the steps of a composite action. Always false until ParseAction is ported.
    pub composite: bool,
    pub pos: Pos,
}

/// The root of the syntax tree of a workflow file.
#[derive(Debug, Clone, PartialEq, Default)]
pub struct Workflow {
    pub name: Option<Str>,
    pub description: Option<Str>,
    pub run_name: Option<Str>,
    /// The events which trigger the workflow. `None` when `on` is missing.
    pub on: Option<Vec<Event>>,
    pub permissions: Option<Permissions>,
    pub cache_mode: Option<Str>,
    pub env: Option<Env>,
    pub defaults: Option<Defaults>,
    pub concurrency: Option<Concurrency>,
    /// The jobs by their lowercased IDs. `None` when `jobs` is missing.
    pub jobs: Option<IndexMap<String, Job>>,
    // TODO: `Comments` (comments.go), the comments of the source by line.
    // TODO: `Action` (action_file.go), set by ParseAction for an action.yml.
    // TODO: the fields which the linter fills before running the rules: `inheritedSecrets`, `callerEvents`,
    // `callerJobs` and `calleeGroups`.
    /// The content of the source file.
    pub source: String,
}

impl Workflow {
    /// The `workflow_call` event, if the workflow has one.
    pub fn find_workflow_call_event(&self) -> Option<&WorkflowCallEvent> {
        self.on.iter().flatten().find_map(|e| match e {
            Event::WorkflowCall(c) => Some(c),
            _ => None,
        })
    }
}
