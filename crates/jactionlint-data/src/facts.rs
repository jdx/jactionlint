//! The document of `--export-facts` (facts.go) and its JSON Schema (facts_schema.go): what the workflows and actions
//! of a repository declare and what the call graph knows, with positions and an explicit word wherever a value is
//! unknown. These are the types and the schema; the export from the syntax tree comes with the linter.
//!
//! The document says what a file declares and what the call graph of the repository knows. It does not say what a
//! run does: a fact that depends on the run is "unknown", never a guess. The facts are not findings, so the
//! configuration, the profile and the ignores do not change them.
//!
//! The types serialize as the Go structs do: the fields in the same order, `omitempty` fields skipped when empty,
//! maps sorted by key. [`Facts::marshal`] writes the bytes of `json.MarshalIndent` of v2.

#[cfg(test)]
#[path = "facts_tests.rs"]
mod tests;

use serde::{Deserialize, Serialize};
use std::collections::BTreeMap;
use std::io;

/// Where the JSON Schema of `--export-facts` is published (`FactsSchemaURL`).
pub const FACTS_SCHEMA_URL: &str =
    "https://raw.githubusercontent.com/jdx/jactionlint/main/schema/jactionlint-facts.json";

/// The JSON Schema (draft-07) of the document, as `--print-facts-schema` prints it (`FactsSchema()`), with the final
/// newline. facts_schema.json is the source of the schema: `cargo xtask schema` writes it to
/// schema/jactionlint-facts.json, and the tests check that the types match it.
pub const FACTS_SCHEMA: &str = include_str!("facts_schema.json");

/// The version of the facts document (`FactsVersion`). A field is not removed and does not change its meaning within
/// a version; fields can be added, so a reader ignores the ones it does not know.
pub const FACTS_VERSION: i64 = 1;

fn is_false(b: &bool) -> bool {
    !*b
}

fn is_zero(n: &usize) -> bool {
    *n == 0
}

/// The filters of an event as v2 writes them: the values of a filter are the nil slice of Go when there are none
/// (`branches: []`), which is `null` in JSON, not `[]`. v2's own schema wants an array there, so its test of the
/// schema fails for such a document; the port writes what v2 writes.
mod nil_slices {
    use serde::{Deserialize, Deserializer, Serializer};
    use std::collections::BTreeMap;

    pub fn serialize<S: Serializer>(m: &BTreeMap<String, Vec<String>>, s: S) -> Result<S::Ok, S::Error> {
        s.collect_map(m.iter().map(|(k, v)| (k, (!v.is_empty()).then_some(v))))
    }

    pub fn deserialize<'de, D: Deserializer<'de>>(d: D) -> Result<BTreeMap<String, Vec<String>>, D::Error> {
        let m = BTreeMap::<String, Option<Vec<String>>>::deserialize(d)?;
        Ok(m.into_iter().map(|(k, v)| (k, v.unwrap_or_default())).collect())
    }
}

/// The document of `--export-facts`.
#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
pub struct Facts {
    pub version: i64,
    pub tool: String,
    pub tool_version: String,
    /// The workflow files that were exported, in the order of their paths.
    pub workflows: Vec<WorkflowFacts>,
    /// The action.yml files that were exported.
    pub actions: Vec<ActionFacts>,
    /// The local calls of the exported files: a job that calls a reusable workflow of the repository, and a step that
    /// runs a local action. The callee need not be in `workflows` or `actions`.
    pub calls: Vec<CallFacts>,
}

impl Facts {
    /// The document as v2 writes it (`Facts.Marshal`): indented by two spaces, `<`, `>` and `&` escaped as in Go,
    /// with a final newline.
    pub fn marshal(&self) -> String {
        let mut out = Vec::new();
        let mut ser = serde_json::Serializer::with_formatter(&mut out, GoFormatter::new());
        self.serialize(&mut ser).expect("the facts are strings, numbers and booleans");
        out.push(b'\n');
        String::from_utf8(out).expect("serde_json writes UTF-8")
    }
}

/// A position in a file: 1-based, the column counted in Unicode code points.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct Location {
    pub line: usize,
    pub column: usize,
}

/// A string of the file. `dynamic` is true when it contains a `${{ }}` expression, so its value is known only when
/// the workflow runs: `value` is then the text as written.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct StringFact {
    pub value: String,
    #[serde(default, skip_serializing_if = "is_false")]
    pub dynamic: bool,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub location: Option<Location>,
}

/// A number of the file, or an expression (`dynamic`) that decides it.
#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
pub struct NumberFact {
    /// The number. It is 0 when `dynamic` is true.
    pub value: f64,
    #[serde(default, skip_serializing_if = "is_false")]
    pub dynamic: bool,
    #[serde(default, skip_serializing_if = "String::is_empty")]
    pub expression: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub location: Option<Location>,
}

/// One input of a call: a key of `with:` of a step or of a job that calls a reusable workflow.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct InputFact {
    pub name: String,
    pub value: String,
    #[serde(default, skip_serializing_if = "is_false")]
    pub dynamic: bool,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub location: Option<Location>,
}

/// An event of `on:`.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct EventFacts {
    pub name: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub location: Option<Location>,
    /// The activity types of the event. Empty means the default types of the event.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub types: Vec<String>,
    /// The branch, tag and path filters by their key (`branches`, `paths-ignore`, ...). A filter without values is
    /// written as `null`, as v2 does.
    #[serde(default, skip_serializing_if = "BTreeMap::is_empty", with = "nil_slices")]
    pub filters: BTreeMap<String, Vec<String>>,
    /// The cron expressions of the event `schedule`.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub schedules: Vec<String>,
    /// The names of the inputs of workflow_dispatch and workflow_call.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub inputs: Vec<String>,
}

/// The permissions a file declares for the token.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct PermissionFacts {
    /// False when the file has no `permissions:` at this level.
    pub declared: bool,
    /// A scope to `read`, `write` or `none`, or to `unknown` when an expression decides it or the value is not one
    /// that GitHub accepts. The scope `*` is read-all or write-all, and `none` for an empty mapping.
    #[serde(default, skip_serializing_if = "BTreeMap::is_empty")]
    pub scopes: BTreeMap<String, String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub location: Option<Location>,
}

/// The permissions the token of a job has.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct EffectivePermissions {
    /// `job` (the job declares them), `workflow` (it inherits those of the workflow) or `repository-setting`: neither
    /// declares them, so the default token of the repository applies, which the file does not say. `scopes` is
    /// empty then, and that means unknown, not none.
    pub source: String,
    #[serde(default, skip_serializing_if = "BTreeMap::is_empty")]
    pub scopes: BTreeMap<String, String>,
}

/// A `concurrency:` of a workflow or a job.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct ConcurrencyFacts {
    /// `mapping` (group and cancel-in-progress), `group` (only a group name, which cannot cancel) or `expression`
    /// (the whole key is an expression, so the group and the flag are unknown).
    pub form: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub group: Option<StringFact>,
    /// `true`, `false`, `unset` (not written: nothing is cancelled) or `unknown` (an expression).
    pub cancel_in_progress: String,
    /// The queue strategy, when written.
    #[serde(default, skip_serializing_if = "String::is_empty")]
    pub queue: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub location: Option<Location>,
}

/// The facts of one workflow file.
#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
pub struct WorkflowFacts {
    /// Relative to the root of the repository, with `/` as the separator (relative to the working directory when the
    /// file belongs to no repository).
    pub path: String,
    /// False when the file is not valid YAML. It has no other fact then.
    pub parsed: bool,
    /// The number of syntax errors of the file. The facts are what could be read.
    #[serde(default, skip_serializing_if = "is_zero")]
    pub syntax_errors: usize,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub name: Option<StringFact>,
    pub events: Vec<EventFacts>,
    /// True when the workflow has the event workflow_call.
    pub callable: bool,
    /// Who calls a callable workflow in this repository. Absent for a workflow that is not callable and when the file
    /// belongs to no repository.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub called_by: Option<CalledByFacts>,
    pub permissions: PermissionFacts,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub concurrency: Option<ConcurrencyFacts>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub cache_mode: Option<StringFact>,
    pub jobs: Vec<JobFacts>,
}

/// The local callers of a reusable workflow.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct CalledByFacts {
    /// The files that call it directly, sorted: workflows and composite actions of the repository.
    pub callers: Vec<String>,
    /// The events of the workflows that reach it, directly or through other reusable workflows, without
    /// workflow_call. Sorted.
    pub events: Vec<String>,
    /// True when every chain of calls ends in a workflow of this repository with events of its own. False when
    /// nothing in the repository calls the workflow, or a caller is itself only called: another repository may then
    /// call it on any event, and `events` is not all of them.
    pub known: bool,
}

/// The facts of one job.
#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
pub struct JobFacts {
    pub id: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub location: Option<Location>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub name: Option<StringFact>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub needs: Vec<String>,
    /// The labels of runs-on.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub runs_on: Vec<String>,
    /// An expression decides the labels (`DynamicRunsOn`).
    #[serde(default, skip_serializing_if = "is_false")]
    pub runs_on_dynamic: bool,
    /// The permissions the job declares.
    pub permissions: PermissionFacts,
    /// The permissions its token has.
    pub effective_permissions: EffectivePermissions,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub concurrency: Option<ConcurrencyFacts>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub environment: Option<StringFact>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub timeout_minutes: Option<NumberFact>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub cache_mode: Option<StringFact>,
    /// The condition as written, without `${{ }}`. It is not evaluated.
    #[serde(rename = "if", default, skip_serializing_if = "Option::is_none")]
    pub if_cond: Option<String>,
    /// Set when the job calls a reusable workflow.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub uses: Option<JobUsesFacts>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub steps: Vec<StepFacts>,
}

/// A job that calls a reusable workflow: the fields of [`UsesFacts`], then its own.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct JobUsesFacts {
    #[serde(flatten)]
    pub uses: UsesFacts,
    /// True for `secrets: inherit`.
    pub secrets_inherit: bool,
    /// The names of the secrets that the call passes by name.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub secrets: Vec<String>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub inputs: Vec<InputFact>,
}

/// A `uses:` value.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct UsesFacts {
    /// The value as written (`Raw`).
    #[serde(rename = "uses")]
    pub raw: String,
    /// `action`, `reusable-workflow`, `docker`, `local` or `invalid`.
    pub kind: String,
    /// The value has an expression.
    #[serde(default, skip_serializing_if = "is_false")]
    pub dynamic: bool,
    /// `owner/repo` of an action or a reusable workflow of another repository.
    #[serde(default, skip_serializing_if = "String::is_empty")]
    pub repository: String,
    /// What follows `@`.
    #[serde(rename = "ref", default, skip_serializing_if = "String::is_empty")]
    pub git_ref: String,
    /// `full-sha`, `short-sha`, `semver-tag`, `other-tag-or-branch`, `digest` or `none`.
    #[serde(default, skip_serializing_if = "String::is_empty")]
    pub ref_kind: String,
    /// The canonical `./path` of a local action or workflow.
    #[serde(default, skip_serializing_if = "String::is_empty")]
    pub path: String,
}

/// A step. A step of a `parallel:` group is listed after the group, in the order of the source.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct StepFacts {
    /// The position of the step in the job, from 0.
    pub index: usize,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub location: Option<Location>,
    #[serde(default, skip_serializing_if = "String::is_empty")]
    pub id: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub name: Option<StringFact>,
    /// `run`, `action` or `parallel`.
    pub kind: String,
    /// The condition as written, without `${{ }}`.
    #[serde(rename = "if", default, skip_serializing_if = "Option::is_none")]
    pub if_cond: Option<String>,
    /// The shell of a run step, when written.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub shell: Option<StringFact>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub uses: Option<UsesFacts>,
    /// The keys of `with:` of an action step.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub inputs: Vec<InputFact>,
    /// The whole `with:` is an expression, so `inputs` is not all of them.
    #[serde(default, skip_serializing_if = "is_false")]
    pub inputs_dynamic: bool,
}

/// The facts of an action.yml.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct ActionFacts {
    /// The file, relative to the root of the repository with `/` as the separator.
    pub path: String,
    pub parsed: bool,
    #[serde(default, skip_serializing_if = "is_zero")]
    pub syntax_errors: usize,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub name: Option<StringFact>,
    /// The runtime: `composite`, `docker` or `node20` and the like.
    #[serde(default, skip_serializing_if = "String::is_empty")]
    pub using: String,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub inputs: Vec<String>,
    /// Which workflows of the repository run it. Absent when the file belongs to no repository.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub called_by: Option<ActionCalledByFacts>,
    /// The steps of a composite action.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub steps: Vec<StepFacts>,
}

/// The local workflows that run an action.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct ActionCalledByFacts {
    /// False when no workflow of the repository runs the action: it may be published for other repositories, and its
    /// events are unknown.
    pub known: bool,
    pub callers: Vec<ActionCallerFacts>,
}

/// One workflow that runs an action.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct ActionCallerFacts {
    pub workflow: String,
    /// The local actions and reusable workflows between the workflow and the action, outermost first. Empty when a
    /// step of the workflow runs the action.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub via: Vec<String>,
    /// The events of the workflow, without workflow_call. Empty means they are not known.
    pub events: Vec<String>,
    /// What the steps of the workflow pass in `with:`, only when a step of the workflow runs the action itself.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub inputs: Vec<InputFact>,
}

/// A call of a local reusable workflow or action.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct CallFacts {
    /// `reusable-workflow` or `action`.
    pub kind: String,
    /// The file with the call.
    pub from: String,
    /// The job with the call.
    #[serde(default, skip_serializing_if = "String::is_empty")]
    pub job: String,
    /// The index of the step, absent for a job that calls a workflow.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub step: Option<usize>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub location: Option<Location>,
    /// The file or the directory of the callee, relative to the root of the repository.
    pub to: String,
    /// The permissions of the token of the calling job: what the callee can have at most.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub permissions: Option<EffectivePermissions>,
    /// The events of the calling workflow (without workflow_call). Empty means that no event of its own is known.
    pub events: Vec<String>,
}

/// The output of `json.MarshalIndent(v, "", "  ")` of Go: the indentation of [`serde_json::ser::PrettyFormatter`],
/// with `<`, `>`, `&`, U+2028 and U+2029 escaped as `<` and the like, and floats written as Go writes them.
struct GoFormatter<'a>(serde_json::ser::PrettyFormatter<'a>);

impl GoFormatter<'_> {
    fn new() -> Self {
        GoFormatter(serde_json::ser::PrettyFormatter::with_indent(b"  "))
    }
}

impl serde_json::ser::Formatter for GoFormatter<'_> {
    fn write_string_fragment<W: ?Sized + io::Write>(&mut self, w: &mut W, fragment: &str) -> io::Result<()> {
        let mut start = 0;
        for (i, c) in fragment.char_indices() {
            let esc = match c {
                '<' => "\\u003c",
                '>' => "\\u003e",
                '&' => "\\u0026",
                '\u{2028}' => "\\u2028",
                '\u{2029}' => "\\u2029",
                _ => continue,
            };
            w.write_all(&fragment.as_bytes()[start..i])?;
            w.write_all(esc.as_bytes())?;
            start = i + c.len_utf8();
        }
        w.write_all(&fragment.as_bytes()[start..])
    }

    fn write_f64<W: ?Sized + io::Write>(&mut self, w: &mut W, value: f64) -> io::Result<()> {
        w.write_all(go_json_float(value).as_bytes())
    }

    fn begin_array<W: ?Sized + io::Write>(&mut self, w: &mut W) -> io::Result<()> {
        self.0.begin_array(w)
    }

    fn end_array<W: ?Sized + io::Write>(&mut self, w: &mut W) -> io::Result<()> {
        self.0.end_array(w)
    }

    fn begin_array_value<W: ?Sized + io::Write>(&mut self, w: &mut W, first: bool) -> io::Result<()> {
        self.0.begin_array_value(w, first)
    }

    fn end_array_value<W: ?Sized + io::Write>(&mut self, w: &mut W) -> io::Result<()> {
        self.0.end_array_value(w)
    }

    fn begin_object<W: ?Sized + io::Write>(&mut self, w: &mut W) -> io::Result<()> {
        self.0.begin_object(w)
    }

    fn end_object<W: ?Sized + io::Write>(&mut self, w: &mut W) -> io::Result<()> {
        self.0.end_object(w)
    }

    fn begin_object_key<W: ?Sized + io::Write>(&mut self, w: &mut W, first: bool) -> io::Result<()> {
        self.0.begin_object_key(w, first)
    }

    fn begin_object_value<W: ?Sized + io::Write>(&mut self, w: &mut W) -> io::Result<()> {
        self.0.begin_object_value(w)
    }

    fn end_object_value<W: ?Sized + io::Write>(&mut self, w: &mut W) -> io::Result<()> {
        self.0.end_object_value(w)
    }
}

/// A float as encoding/json writes it: the shortest decimal that reads back, with an exponent below 1e-6 and from
/// 1e21 on (`floatEncoder.encode`).
fn go_json_float(f: f64) -> String {
    let abs = f.abs();
    let exponent = abs != 0.0 && !(1e-6..1e21).contains(&abs);
    if let Some((digits, exp)) = go_shortest_tie(f) {
        return go_format_digits(f.is_sign_negative(), &digits, exp, exponent);
    }
    if exponent {
        let s = format!("{f:e}");
        match s.split_once('e') {
            Some((m, e)) if !e.starts_with('-') => format!("{m}e+{e}"),
            _ => s,
        }
    } else {
        format!("{f}")
    }
}

/// The digits and the decimal exponent of strconv's shortest decimal of `f`, when they differ from Rust's. Both pick
/// the shortest decimal nearest to `f`, but when `f` lies exactly halfway between two of them, Rust takes the larger
/// and strconv the one with an even last digit.
fn go_shortest_tie(f: f64) -> Option<(String, i32)> {
    let s = format!("{:e}", f.abs());
    let (mantissa, exp) = s.split_once('e')?;
    let mut digits: Vec<u8> = mantissa.bytes().filter(|&b| b != b'.').collect();
    let last = *digits.last()?;
    if (last - b'0').is_multiple_of(2) {
        return None;
    }
    // The exact value of a double has at most 767 significant digits.
    let exact = format!("{:.800e}", f.abs());
    let (exact_mantissa, exact_exp) = exact.split_once('e')?;
    if exact_exp != exp {
        return None;
    }
    let exact_digits: Vec<u8> = exact_mantissa.bytes().filter(|&b| b != b'.').collect();
    let exact_digits = &exact_digits[..exact_digits.iter().rposition(|&b| b != b'0')? + 1];
    // A shortest decimal never ends in 0, so the neighbors of an odd last digit differ only in that digit.
    let n = digits.len();
    let halfway = exact_digits.len() == n + 1
        && exact_digits[n] == b'5'
        && exact_digits[n - 1] == last - 1
        && exact_digits[..n - 1] == digits[..n - 1];
    if !halfway {
        return None;
    }
    digits[n - 1] = last - 1;
    Some((String::from_utf8(digits).ok()?, exp.parse().ok()?))
}

/// The decimal `0.d1d2...` times 10 to `exp + 1` in the `'e'` or `'f'` format of strconv, with the exponent of
/// `'e'` cleaned up as encoding/json does (`e-07` to `e-7`).
fn go_format_digits(negative: bool, digits: &str, exp: i32, exponent: bool) -> String {
    let mut out = String::from(if negative { "-" } else { "" });
    if exponent {
        out.push_str(&digits[..1]);
        if digits.len() > 1 {
            out.push('.');
            out.push_str(&digits[1..]);
        }
        out.push_str(&format!("e{}{}", if exp < 0 { '-' } else { '+' }, exp.abs()));
    } else if exp < 0 {
        out.push_str("0.");
        out.push_str(&"0".repeat((-exp - 1) as usize));
        out.push_str(digits);
    } else {
        let int_len = exp as usize + 1;
        if digits.len() <= int_len {
            out.push_str(digits);
            out.push_str(&"0".repeat(int_len - digits.len()));
        } else {
            out.push_str(&digits[..int_len]);
            out.push('.');
            out.push_str(&digits[int_len..]);
        }
    }
    out
}
