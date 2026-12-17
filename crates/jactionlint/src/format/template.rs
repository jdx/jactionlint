//! `--format` templates (`ErrorFormatter` in error.go), in [Tera](https://keats.github.io/tera/docs/) instead of Go's
//! text/template (docs/rust-port.md, decision 2).
//!
//! The template sees `findings`, the list of the findings of the run. Each finding has the fields of
//! `--format json` with the same names (`message`, `filepath`, `line`, `column`, `end_line`, `end_column`, `kind`,
//! `id`, `severity`, `doc_url`, `snippet`, `fix`, `no_fix`, `events`, `permissions`). A field which the JSON leaves
//! out has the zero value of v2 (`""`, `none` for no fix and no `no_fix`, empty lists), so `{% if f.fix %}` tests
//! for a fix. The functions of v2 are:
//!
//! | v2 | Tera |
//! | --- | --- |
//! | `{{json x}}` | `{{ x \| json }}`, the JSON of encoding/json followed by a line feed |
//! | `{{replace x "a" "b"}}` | `{{ x \| replace(from="a", to="b") }}` (Tera's own filter; chain it for more pairs) |
//! | `{{toPascalCase x}}` | `{{ x \| toPascalCase }}` |
//! | `{{getVersion}}` | `{{ getVersion() }}` |
//! | `{{range $r := allRules}}` | `{% for r in allRules() %}`, rules with `id`, `name`, `description`, `group`, `default_level`, `profile`, `url` |
//! | `{{range $k := allKinds}}` | `{% for k in allKinds() %}`, kinds with `name` and `description` |
//!
//! A template of v2 does not work: [`go_template_hint`] recognizes one which Tera does not parse, or which fails while
//! it runs because of a tag of v2 (`{{ end }}`), and the error says how to write it in Tera.

use std::collections::BTreeMap;
use std::ops::Range;
use std::sync::{Arc, Mutex};

use indexmap::IndexMap;
use jactionlint_config::registry::rules;
use jactionlint_core::gofmt::go_quote;
use tera::{Context, Kwargs, State, Tera, Value};

use super::json::{Encoding, Json, encode};
use super::pretty::TemplateFields;
use super::{FormatError, PrintError, to_pascal_case};

const TEMPLATE_NAME: &str = "format";

/// Where the docs explain templates.
const TEMPLATE_DOCS: &str = "https://jactionlint.jdx.dev/output#custom-templates";

/// `unescapeBackslash`: the escapes `\a`, `\b`, `\f`, `\n`, `\r`, `\t`, `\v` and `\\` of the format turned into the
/// characters they stand for, so that `\n` ends a line on the command line.
pub fn unescape_backslash(s: &str) -> String {
    let mut out = String::with_capacity(s.len());
    let mut chars = s.chars().peekable();
    while let Some(c) = chars.next() {
        if c == '\\' {
            let r = match chars.peek() {
                Some('a') => Some('\u{7}'),
                Some('b') => Some('\u{8}'),
                Some('f') => Some('\u{c}'),
                Some('n') => Some('\n'),
                Some('r') => Some('\r'),
                Some('t') => Some('\t'),
                Some('v') => Some('\u{b}'),
                Some('\\') => Some('\\'),
                _ => None,
            };
            if let Some(r) = r {
                chars.next();
                out.push(r);
                continue;
            }
        }
        out.push(c);
    }
    out
}

/// The functions of Go's text/template and of v2 which take their arguments after a space.
const GO_FUNCTIONS: &[&str] = &[
    "json",
    "replace",
    "toPascalCase",
    "printf",
    "print",
    "println",
    "len",
    "index",
    "slice",
    "eq",
    "ne",
    "lt",
    "le",
    "gt",
    "ge",
    "html",
    "js",
    "urlquery",
    "call",
];

/// The actions of Go's text/template.
const GO_ACTIONS: &[&str] = &["range", "end", "if", "else", "with", "define", "template", "block", "break", "continue"];

/// The words of Tera which can follow a name in an expression.
const TERA_WORDS: &[&str] = &["and", "or", "not", "in", "is", "if", "else", "as"];

/// The `{{ }}` tags of the template: the byte range of each tag in `s`, from `{{` to `}}`, and the text between them
/// with its string literals emptied. The text of `{% raw %}` blocks and of `{# #}` comments is not looked at, as
/// Tera's lexer skips it, nor the text of `{% %}` statements.
fn tags(s: &str) -> Vec<(Range<usize>, String)> {
    let mut out = Vec::new();
    let mut rest = s;
    while let Some(i) = rest.find('{') {
        let at = &rest[i..];
        if let Some(comment) = at.strip_prefix("{#") {
            // A comment ends at the first `#}`
            match comment.find("#}") {
                Some(e) => rest = &comment[e + 2..],
                None => break,
            }
            continue;
        }
        if let Some(tag) = at.strip_prefix("{%") {
            if let Some(body) = tera_tag(at, "raw") {
                // A raw block ends at the first `{% endraw %}` tag
                let mut end = None;
                let mut off = 0;
                while let Some(j) = body[off..].find("{%") {
                    if let Some(after) = tera_tag(&body[off + j..], "endraw") {
                        end = Some(after);
                        break;
                    }
                    off += j + 2;
                }
                match end {
                    Some(after) => rest = after,
                    None => break,
                }
            } else {
                // A statement ends at the first `%}` outside its strings, whose text is not a tag
                // (`{% set x = '{{.Message}}' %}`)
                match tera_statement_end(tag) {
                    Some(e) => rest = &tag[e..],
                    None => break,
                }
            }
            continue;
        }
        if !at.starts_with("{{") {
            rest = &at[1..];
            continue;
        }
        let start = s.len() - at.len();
        let body = &at[2..];
        let mut tag = String::new();
        let mut quote: Option<char> = None;
        let mut end = body.len();
        let mut it = body.char_indices().peekable();
        while let Some((j, c)) = it.next() {
            match quote {
                Some(q) => {
                    if c == '\\' && q != '`' {
                        it.next();
                    } else if c == q {
                        quote = None;
                        tag.push(q);
                    }
                }
                None => {
                    if c == '}' && body[j..].starts_with("}}") {
                        end = j + 2;
                        break;
                    }
                    if matches!(c, '"' | '\'' | '`') {
                        quote = Some(c);
                    }
                    tag.push(c);
                }
            }
        }
        let end = end.min(body.len());
        out.push((start..start + 2 + end, tag));
        rest = &body[end..];
    }
    out
}

/// The offset in `body`, the text after `{%`, of the end of the `%}` which closes the statement, if one does. As in
/// Tera's lexer, a string is quoted with `"`, `'` or `` ` ``, a backslash in it escapes the next character, and a
/// `%}` in a string does not end the statement.
fn tera_statement_end(body: &str) -> Option<usize> {
    let mut quote: Option<char> = None;
    let mut it = body.char_indices();
    while let Some((j, c)) = it.next() {
        match quote {
            Some(q) => {
                if c == '\\' {
                    it.next();
                } else if c == q {
                    quote = None;
                }
            }
            None => {
                if c == '%' && body[j..].starts_with("%}") {
                    return Some(j + 2);
                }
                if matches!(c, '"' | '\'' | '`') {
                    quote = Some(c);
                }
            }
        }
    }
    None
}

/// The text after a `{% name %}` tag at the start of `s`, if it starts with one (`skip_tag` in Tera's lexer:
/// `{%`, an optional `-`, ASCII spaces, the name, ASCII spaces, an optional `-` and `%}`).
fn tera_tag<'a>(s: &'a str, name: &str) -> Option<&'a str> {
    let t = s.strip_prefix("{%")?;
    let t = t.strip_prefix('-').unwrap_or(t);
    let t = t.trim_start_matches(|c: char| c.is_ascii_whitespace());
    let t = t.strip_prefix(name)?;
    let t = t.trim_start_matches(|c: char| c.is_ascii_whitespace());
    let t = t.strip_prefix('-').unwrap_or(t);
    t.strip_prefix("%}")
}

fn is_ident(c: char) -> bool {
    c.is_alphanumeric() || c == '_'
}

/// Why the format looks like a Go template of v2 (`{{range ...}}`, `{{.Field}}`, `{{json .}}`, `$x.Field`), if it
/// does. It is asked only about a format which Tera does not parse, or whose template fails while it runs, so that
/// a valid Tera template which looks a little like Go (`{{ block.name }}`, `{% set end = 1 %}{{ end }}`) works.
pub fn go_template_hint(format: &str) -> Option<String> {
    go_template_tags(format).into_iter().next().map(|h| h.why)
}

/// A `{{ }}` tag of the format which looks like a Go template of v2.
struct GoTag {
    /// The byte range of the tag in the format, from `{{` to `}}`
    range: Range<usize>,
    /// Why it looks like Go
    why: String,
    /// The name which Tera reads as a variable where v2 has an action or a function, as `end` in `{{end}}` and
    /// `getVersion` in `{{getVersion}}`. Tera parses such a tag, and it fails while it runs when the name is not
    /// defined. `None` when the tag looks like Go for another reason.
    name: Option<String>,
}

/// The tags of the format which look like a Go template of v2, in the order of the format.
fn go_template_tags(format: &str) -> Vec<GoTag> {
    tags(format)
        .into_iter()
        .filter_map(|(range, tag)| go_tag(&tag).map(|(why, name)| GoTag { range, why, name }))
        .collect()
}

/// Why the text of a tag looks like Go, and the name which Tera reads as a variable in it if there is one.
fn go_tag(tag: &str) -> Option<(String, Option<String>)> {
    let t = tag.strip_prefix('-').unwrap_or(tag);
    let t = t.strip_suffix('-').unwrap_or(t).trim();
    if t.starts_with("/*") {
        return Some((format!("{{{{{t}}}}} is a comment of Go templates"), None));
    }
    if t.contains('$') {
        return Some(("a Go template names a variable with $".to_string(), None));
    }
    // A dot which does not follow a name, a parenthesis or a bracket is the value of Go's `.` (`{{.Message}}`).
    // Tera's optional chaining `f.fix?.description` and its spread `[...a]` and `{...m}` are not, and Go has
    // neither `?` nor `...`.
    let mut prev: Option<char> = None;
    let mut chars = t.char_indices();
    while let Some((i, c)) = chars.next() {
        if t[i..].starts_with("...") {
            chars.nth(1);
            prev = Some('.');
            continue;
        }
        if c == '.' && !prev.is_some_and(|p| is_ident(p) || matches!(p, ')' | ']' | '"' | '?')) {
            return Some(("a Go template refers to the value with a dot, as in {{.Message}}".to_string(), None));
        }
        if !c.is_whitespace() || prev.is_none() {
            prev = Some(c);
        } else {
            prev = Some(' ');
        }
    }
    let first: String = t.chars().take_while(|&c| is_ident(c)).collect();
    let after = t[first.len()..].trim_start();
    // An action stands alone (`{{end}}`) or takes a pipeline after a space (`{{if $x}}`). A name followed by
    // anything else is a Tera variable of that name (`{{ block.name }}`, `{{ range | length }}`).
    let next: String = after.chars().take_while(|&c| is_ident(c)).collect();
    let action_args = after.len() < t.len() - first.len()
        && after.starts_with(|c: char| is_ident(c) || matches!(c, '"' | '\'' | '`' | '$' | '.' | '('))
        && !TERA_WORDS.contains(&next.as_str());
    if GO_ACTIONS.contains(&first.as_str())
        && (after.is_empty() || action_args)
        && !(first == "range" && after.starts_with('('))
    {
        return Some((format!("{{{{{first}}}}} is an action of Go templates"), Some(first)));
    }
    if ["getVersion", "allRules", "allKinds"].contains(&first.as_str()) && !after.starts_with('(') {
        return Some((format!("{first} is called without parentheses"), Some(first)));
    }
    // A function which takes its arguments after a space: `{{json .}}`, `{{x | printf "%q"}}`
    for segment in t.split('|') {
        let s = segment.trim();
        let word: String = s.chars().take_while(|&c| is_ident(c)).collect();
        if !GO_FUNCTIONS.contains(&word.as_str()) {
            continue;
        }
        let arg = &s[word.len()..];
        if !arg.starts_with(char::is_whitespace) {
            continue;
        }
        let arg = arg.trim_start();
        let next: String = arg.chars().take_while(|&c| is_ident(c)).collect();
        if arg.starts_with(|c: char| is_ident(c) || matches!(c, '"' | '\'' | '`' | '('))
            && !TERA_WORDS.contains(&next.as_str())
        {
            return Some((format!("{word} takes its arguments after a space, as a function of Go templates"), None));
        }
    }
    None
}

/// A kind of findings for `allKinds()`: the legacy name of a checker and its description.
type Kinds = Arc<Mutex<BTreeMap<String, String>>>;

/// A `--format` template (`ErrorFormatter`).
pub struct TemplateFormatter {
    tera: Tera,
    kinds: Kinds,
    /// The quoted format, for the message about a v2 template
    quoted: String,
    /// The tags which look like v2 but which Tera parses, reading a name as a variable (`{{ end }}`)
    go_tags: Vec<GoTag>,
}

impl std::fmt::Debug for TemplateFormatter {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("TemplateFormatter").finish_non_exhaustive()
    }
}

impl TemplateFormatter {
    /// `NewErrorFormatter`: parses the template, after unescaping its backslash escapes. A template of v2 is an
    /// error which says how to write it in Tera.
    pub fn new(format: &str, version: &str) -> Result<TemplateFormatter, FormatError> {
        if !format.contains("{{") && !format.contains("{%") {
            return Err(FormatError::usage(format!(
                "template to format error messages must contain at least one {{{{ }}}} or {{% %}} placeholder: {format}"
            )));
        }
        let src = unescape_backslash(format);

        let kinds: Kinds = Arc::new(Mutex::new(BTreeMap::from([(
            "syntax-check".to_string(),
            "Checks for GitHub Actions workflow syntax".to_string(),
        )])));
        let mut tera = Tera::default();
        tera.autoescape_on(Vec::<&str>::new());
        tera.register_filter("json", |v: Value, _: Kwargs, _: &State| -> tera::TeraResult<String> {
            let j = tera_to_json(&v)?;
            Ok(encode(&j, Encoding::default()))
        });
        tera.register_filter("toPascalCase", |s: &str, _: Kwargs, _: &State| to_pascal_case(s));
        let version = version.to_string();
        tera.register_function("getVersion", move |_: Kwargs, _: &State| version.clone());
        tera.register_function("allRules", |_: Kwargs, _: &State| all_rules());
        let k = kinds.clone();
        tera.register_function("allKinds", move |_: Kwargs, _: &State| {
            let k = k.lock().unwrap_or_else(|e| e.into_inner());
            k.iter()
                .map(|(name, desc)| {
                    let mut m = IndexMap::new();
                    m.insert("name".to_string(), Value::from(name.as_str()));
                    m.insert("description".to_string(), Value::from(desc.as_str()));
                    Value::from(m)
                })
                .collect::<Vec<_>>()
        });
        // A template of v2 is told apart only when Tera does not parse it: a valid Tera template is never refused
        let go_tags = go_template_tags(&src);
        let go_hint = go_tags.first().map(|t| t.why.clone());
        if let Err(e) = tera.add_raw_template(TEMPLATE_NAME, &src) {
            if let Some(why) = go_hint {
                return Err(FormatError::go_template(format!(
                    "template {} is a Go template of jactionlint v2, which v3 does not read: {why}. {}",
                    go_quote(format),
                    go_template_help()
                )));
            }
            return Err(FormatError::usage(format!(
                "template {} to format error messages could not be parsed: {e}",
                go_quote(format)
            )));
        }
        // One which Tera parses but which fails while it runs (`{{ end }}`, `{{ getVersion | json }}`) may be one too
        let go_tags = go_tags.into_iter().filter(|t| t.name.is_some()).collect();
        Ok(TemplateFormatter { tera, kinds, quoted: go_quote(format), go_tags })
    }

    /// `RegisterRule`: adds the kind of a rule to the ones of `allKinds()`. A kind which is there already keeps its
    /// description. It can be called from several threads.
    pub fn register_kind(&self, name: &str, description: &str) {
        let mut k = self.kinds.lock().unwrap_or_else(|e| e.into_inner());
        k.entry(name.to_string()).or_insert_with(|| description.to_string());
    }

    /// `Print`: renders the template with the findings. A failure is a v2 template in `--format` only when it comes
    /// from a tag which looks like v2 because its name is not defined; any other failure exits with status 3, as a
    /// template which fails while it runs does in v2.
    pub fn print(&self, fields: &[TemplateFields]) -> Result<String, PrintError> {
        let mut ctx = Context::new();
        ctx.insert_value("findings", Value::from(fields.iter().map(fields_value).collect::<Vec<_>>()));
        self.tera.render(TEMPLATE_NAME, &ctx).map_err(|e| match self.go_cause(&e, &ctx) {
            Some(tag) => PrintError(
                format!(
                    "could not format error messages: {e}. The template {} may be a Go template of jactionlint v2, \
                     which v3 does not read: {}. {}",
                    self.quoted,
                    tag.why,
                    go_template_help()
                ),
                true,
            ),
            None => PrintError::new(format!("could not format error messages: {e}")),
        })
    }

    /// The tag which looks like v2 that made the run fail with `err`, if one did: the error points into the tag, and
    /// the run fails otherwise once the name of the tag is defined. A tag whose name the template defines itself
    /// (`{% set end = 1 %}{{ end.x }}`) fails the same way then, as the template's own variable hides the one of the
    /// context, so its failure is not one of v2.
    fn go_cause(&self, err: &tera::Error, ctx: &Context) -> Option<&GoTag> {
        let tera::ErrorKind::RenderingError(report) = err.kind() else {
            return None;
        };
        let at = report.span().range.clone();
        let tag = self.go_tags.iter().find(|t| t.range.start <= at.start && at.end <= t.range.end)?;
        let mut ctx = ctx.clone();
        ctx.insert_value(tag.name.clone()?, Value::none());
        match self.tera.render(TEMPLATE_NAME, &ctx) {
            Err(again) if again.kind() == err.kind() => None,
            _ => Some(tag),
        }
    }
}

/// How v3 writes the templates of v2, for the message about one.
fn go_template_help() -> String {
    format!(
        "v3 writes templates in Tera: \
         `{{% for f in findings %}}{{{{ f.filepath }}}}:{{{{ f.line }}}}: {{{{ f.message }}}}\\n{{% endfor %}}` is the v2 \
         template `{{{{range $err := .}}}}{{{{$err.Filepath}}}}:{{{{$err.Line}}}}: {{{{$err.Message}}}}\\n{{{{end}}}}`, and \
         the fields of a finding have the names of --format json. The formats github, sarif, json and jsonl cover \
         what most templates were for. See {TEMPLATE_DOCS}"
    )
}

/// The rules for `allRules()`.
fn all_rules() -> Vec<Value> {
    rules()
        .iter()
        .map(|r| {
            let mut m = IndexMap::new();
            m.insert("id".to_string(), Value::from(r.id));
            m.insert("name".to_string(), Value::from(to_pascal_case(r.id)));
            m.insert("description".to_string(), Value::from(r.summary));
            m.insert("group".to_string(), Value::from(r.group.as_str()));
            m.insert("default_level".to_string(), Value::from(r.default_level.as_str()));
            m.insert("profile".to_string(), Value::from(r.profile.map_or("", |p| p.as_str())));
            m.insert("url".to_string(), Value::from(r.doc_url()));
            Value::from(m)
        })
        .collect()
}

/// The members of a finding in a template, in the order of its JSON.
const FINDING_KEYS: &[&str] = &[
    "message",
    "filepath",
    "line",
    "column",
    "kind",
    "snippet",
    "end_column",
    "id",
    "severity",
    "doc_url",
    "end_line",
    "fix",
    "no_fix",
    "events",
    "permissions",
];
const FIX_KEYS: &[&str] = &["description", "unsafe", "edits"];
const NO_FIX_KEYS: &[&str] = &["code", "reason", "option"];

fn map_value(entries: Vec<(&str, Value)>) -> Value {
    let m: IndexMap<String, Value> = entries.into_iter().map(|(k, v)| (k.to_string(), v)).collect();
    Value::from(m)
}

/// The value of a finding in a template. Every member is there, with the zero value of Go for the ones which the
/// JSON leaves out (`""`, `none` for no fix, empty lists), so that `{% if f.fix %}` and `{{ f.snippet }}` work for
/// every finding.
fn fields_value(f: &TemplateFields) -> Value {
    let fix = f.fix.as_ref().map_or_else(Value::none, |fix| {
        let edits: Vec<Value> = fix
            .edits
            .iter()
            .map(|e| {
                map_value(vec![
                    ("start", Value::from(e.start)),
                    ("end", Value::from(e.end)),
                    ("new_text", Value::from(e.new_text.as_str())),
                ])
            })
            .collect();
        map_value(vec![
            ("description", Value::from(fix.description.as_str())),
            ("unsafe", Value::from(fix.unsafe_)),
            ("edits", Value::from(edits)),
        ])
    });
    let no_fix = f.no_fix.as_ref().map_or_else(Value::none, |n| {
        map_value(vec![
            ("code", Value::from(n.code.as_str())),
            ("reason", Value::from(n.reason.as_str())),
            ("option", Value::from(n.option.as_str())),
        ])
    });
    let permissions: IndexMap<String, Value> =
        f.permissions.iter().map(|(k, v)| (k.clone(), Value::from(v.as_str()))).collect();
    let values = vec![
        Value::from(f.message.as_str()),
        Value::from(f.filepath.as_str()),
        Value::from(f.line),
        Value::from(f.column),
        Value::from(f.kind.as_str()),
        Value::from(f.snippet.as_str()),
        Value::from(f.end_column),
        Value::from(f.id.as_str()),
        Value::from(f.severity.as_str()),
        Value::from(f.doc_url.as_str()),
        Value::from(f.end_line),
        fix,
        no_fix,
        Value::from(f.events.iter().map(|e| Value::from(e.as_str())).collect::<Vec<_>>()),
        Value::from(permissions),
    ];
    map_value(FINDING_KEYS.iter().copied().zip(values).collect())
}

/// Whether the keys of the map are these, in this order.
fn has_keys(m: &tera::Map, keys: &[&str]) -> bool {
    m.len() == keys.len() && m.keys().zip(keys).all(|(k, want)| k.as_str() == Some(want))
}

/// Whether a member of a finding, a fix or a reason without a fix is left out of its JSON (`omitempty`).
fn omitted(keys: &[&str], key: &str, v: &Value) -> bool {
    let empty = v.is_none()
        || v.as_str() == Some("")
        || v.as_bool() == Some(false)
        || v.as_array().is_some_and(<[Value]>::is_empty)
        || v.as_map().is_some_and(|m| m.is_empty());
    let omitempty: &[&str] = match keys {
        k if k == FINDING_KEYS => &["filepath", "snippet", "doc_url", "fix", "no_fix", "events", "permissions"],
        k if k == FIX_KEYS => &["unsafe"],
        _ => &["option"],
    };
    empty && omitempty.contains(&key)
}

/// The JSON of a value of a template for the `json` filter. A finding, its fix and the reason it has none are
/// written as by `--format json`, without the members which their JSON leaves out.
fn tera_to_json(v: &Value) -> tera::TeraResult<Json> {
    use tera::value::ValueKind;
    Ok(match v.kind() {
        ValueKind::Undefined => return Err(tera::Error::message("the json filter got an undefined value")),
        ValueKind::None => Json::Null,
        ValueKind::Bool => Json::Bool(v.as_bool().unwrap_or_default()),
        // An integer keeps its digits, as encoding/json writes an integer of any size. Tera computes in i128, so
        // only a u128 above i128::MAX, which no template makes, is written as a float.
        ValueKind::U64 | ValueKind::I64 | ValueKind::U128 | ValueKind::I128 => match v.as_i128() {
            Some(n) => Json::Int(n),
            None => Json::Float(v.as_f64().unwrap_or_default()),
        },
        ValueKind::F64 => Json::Float(v.as_f64().unwrap_or_default()),
        ValueKind::String => Json::Str(v.as_str().unwrap_or_default().to_string()),
        ValueKind::Array => {
            Json::Array(v.as_array().unwrap_or_default().iter().map(tera_to_json).collect::<Result<_, _>>()?)
        }
        ValueKind::Map => {
            let m = v.as_map().expect("a map");
            let keys = [FINDING_KEYS, FIX_KEYS, NO_FIX_KEYS].into_iter().find(|k| has_keys(m, k));
            let mut members = Vec::new();
            for (k, item) in m {
                let key = k.to_string();
                if let Some(keys) = keys {
                    if omitted(keys, &key, item) {
                        continue;
                    }
                    // A fix without edits has a nil slice of them in Go
                    if keys == FIX_KEYS && key == "edits" && item.as_array().is_some_and(<[Value]>::is_empty) {
                        members.push((key, Json::Null));
                        continue;
                    }
                }
                members.push((key, tera_to_json(item)?));
            }
            Json::Object(members)
        }
        _ => Json::Str(String::from_utf8_lossy(v.as_bytes().unwrap_or_default()).into_owned()),
    })
}
