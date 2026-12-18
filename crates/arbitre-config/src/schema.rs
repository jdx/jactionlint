//! The JSON Schemas of arbitre (config_schema.go): the one of the config file, generated from the rule registry
//! and the keys the config parser knows, and the one of `--format json` and `--format jsonl`. They are committed as
//! schema/arbitre-config.json and schema/arbitre-output.json, which the tests compare byte for byte.

use std::collections::BTreeMap;

use arbitre_core::NoFixCode;

use crate::config::{
    ASSUME_DEFAULT_PERMISSIONS_PERMISSIVE, ASSUME_DEFAULT_PERMISSIONS_RESTRICTED, CONFIG_SCHEMA_URL,
    GENERATED_FILES_REPORT, GENERATED_FILES_SKIP, GENERATED_FILES_SKIP_POLICY, PLATFORM_FORGEJO, PLATFORM_GITEA,
    PLATFORM_GITHUB, RUNNER_PROVIDER_NAMES,
};
use crate::gojson::{self, Json};
use crate::goregex::quote_meta;
use crate::online::{DEFAULT_ONLINE_IN_FLIGHT, DEFAULT_ONLINE_RETRIES, MAX_ONLINE_IN_FLIGHT, MAX_ONLINE_RETRIES};
use crate::registry::{
    DEPRECATED_PROFILE_ALL, DEPRECATED_PROFILE_STRICT, OptionDefault, OptionKind, Profile, RuleInfo, RuleOption, rules,
};
use crate::required::REQUIRED_CHECK_EVENTS;
use crate::shellcheck::SHELLCHECK_DEFAULT_EXCLUDES;

/// `OutputSchemaURL`: where the JSON Schema of `--format json` is published.
pub const OUTPUT_SCHEMA_URL: &str = "https://raw.githubusercontent.com/jdx/arbitre/main/schema/arbitre-output.json";

const SCHEMA_DRAFT: &str = "http://json-schema.org/draft-07/schema#";

/// `levelValues`: the severities a rule can be set to in the config file.
const LEVEL_VALUES: &[&str] = &["off", "info", "warn", "warning", "error"];

/// A Go `map[string]any`: written sorted by key.
type Obj = BTreeMap<String, Json>;

fn obj<const N: usize>(pairs: [(&str, Json); N]) -> Obj {
    pairs.into_iter().map(|(k, v)| (k.to_string(), v)).collect()
}

fn j(o: Obj) -> Json {
    Json::map(o)
}

fn s(v: &str) -> Json {
    Json::str(v)
}

fn strs(v: &[&str]) -> Json {
    Json::strings(v)
}

fn s_type(desc: &str, typ: &str) -> Obj {
    obj([("type", s(typ)), ("description", s(desc))])
}

fn s_str(desc: &str) -> Obj {
    s_type(desc, "string")
}

fn s_bool(desc: &str) -> Obj {
    s_type(desc, "boolean")
}

fn s_int(desc: &str) -> Obj {
    let mut o = s_type(desc, "integer");
    o.insert("minimum".into(), Json::Int(0));
    o
}

fn s_int_max(desc: &str, max: i64) -> Obj {
    let mut o = s_int(desc);
    o.insert("maximum".into(), Json::Int(max));
    o
}

fn s_number(desc: &str) -> Obj {
    let mut o = s_type(desc, "number");
    o.insert("minimum".into(), Json::Int(0));
    o
}

fn s_enum(desc: &str, vals: &[&str]) -> Obj {
    let mut o = s_type(desc, "string");
    o.insert("enum".into(), strs(vals));
    o
}

fn s_array(desc: &str, items: Obj) -> Obj {
    obj([("type", s("array")), ("description", s(desc)), ("items", j(items))])
}

fn s_strings(desc: &str) -> Obj {
    s_array(desc, obj([("type", s("string"))]))
}

/// `sGlobs`: a string or a list of strings.
fn s_globs(desc: &str) -> Obj {
    let pat = || obj([("type", s("string")), ("pattern", s("."))]);
    obj([
        ("description", s(desc)),
        ("oneOf", Json::Array(vec![j(pat()), j(obj([("type", s("array")), ("items", j(pat()))]))])),
    ])
}

/// `sObject`: a mapping with the listed properties and no others.
fn s_object(desc: &str, props: Obj, required: &[&str]) -> Obj {
    let mut o = obj([
        ("type", s("object")),
        ("description", s(desc)),
        ("properties", j(props)),
        ("additionalProperties", Json::Bool(false)),
    ]);
    if !required.is_empty() {
        o.insert("required".into(), strs(required));
    }
    o
}

fn s_ref(name: &str) -> Obj {
    obj([("$ref", s(&format!("#/definitions/{name}")))])
}

/// `sDescribedRef`: a reference with a description, in an allOf since draft-07 ignores the keywords beside "$ref".
fn s_described_ref(desc: &str, name: &str) -> Obj {
    obj([("description", s(desc)), ("allOf", Json::Array(vec![j(s_ref(name))]))])
}

fn s_deprecated(mut o: Obj) -> Obj {
    o.insert("deprecated".into(), Json::Bool(true));
    o
}

/// `marshalSchema`: indented by two spaces, without escaping HTML, with a newline at the end.
fn marshal_schema(v: Obj) -> String {
    gojson::encode(&j(v), gojson::Options { escape_html: false, indent: Some("  ") })
}

/// `nullable`: lets the schema accept null too.
fn nullable(o: &mut Obj) {
    match o.get("type") {
        Some(Json::Str(t)) => {
            let t = t.clone();
            o.insert("type".into(), strs(&[&t, "null"]));
        }
        Some(Json::Array(ts)) if !ts.contains(&s("null")) => {
            let mut ts = ts.clone();
            ts.push(s("null"));
            o.insert("type".into(), Json::Array(ts));
        }
        _ => {}
    }
    if let Some(Json::Array(e)) = o.get_mut("enum") {
        e.push(Json::Null); // the empty key is the same as the default
    }
}

fn nullable_array(desc: &str, items: Obj) -> Obj {
    let mut o = s_array(desc, items);
    nullable(&mut o);
    o
}

fn nullable_strings(desc: &str) -> Obj {
    obj([("type", strs(&["array", "null"])), ("description", s(desc)), ("items", j(obj([("type", s("string"))])))])
}

/// `caseInsensitiveAlternatives`: a pattern which matches exactly one of the names in any case.
fn case_insensitive_alternatives(names: &[&str]) -> String {
    let alts: Vec<String> = names
        .iter()
        .map(|n| {
            let mut b = String::new();
            for c in n.chars() {
                let (lo, up) = (c.to_lowercase().to_string(), c.to_uppercase().to_string());
                if lo != up {
                    b.push_str(&format!("[{lo}{up}]"));
                } else {
                    b.push_str(&quote_meta(&c.to_string()));
                }
            }
            b
        })
        .collect();
    format!("^({})$", alts.join("|"))
}

fn rule_ids() -> Vec<&'static str> {
    rules().iter().map(|r| r.id).collect()
}

fn s_ignore(ids: &[&str]) -> Obj {
    let rule_id = || obj([("type", s("string")), ("enum", strs(ids))]);
    let req = |k: &str| j(obj([("required", strs(&[k]))]));
    obj([
        ("type", s("object")),
        ("description", s("One accepted finding.")),
        (
            "properties",
            j(obj([
                (
                    "rule",
                    j(obj([
                        ("description", s("The rule ID, or a list of rule IDs, whose findings are accepted.")),
                        (
                            "oneOf",
                            Json::Array(vec![
                                j(rule_id()),
                                j(obj([("type", s("array")), ("items", j(rule_id())), ("minItems", Json::Int(1))])),
                            ]),
                        ),
                    ])),
                ),
                (
                    "file",
                    j(s_str(
                        "A glob matched against the path of the file, relative to the repository root (** crosses directories).",
                    )),
                ),
                (
                    "uses",
                    j(s_str(
                        "The uses value of the step or of the called workflow: a pattern like actions/checkout or actions/*, a glob for other values (docker://alpine*), or a regular expression between slashes (/^actions\\/(checkout|cache)@/).",
                    )),
                ),
                ("job", j(s_str("The ID of the job."))),
                ("step", j(s_str("The id or the name of the step."))),
                ("reason", j(s_str("Why the finding is accepted. It is for the readers of the file."))),
                (
                    "allow-unused",
                    j(s_bool(
                        "Do not report the entry as unused-ignore when it suppresses nothing, for a finding which comes and goes.",
                    )),
                ),
                (
                    "expires",
                    j(obj([
                        ("type", s("string")),
                        (
                            "description",
                            s(
                                "The last day (YYYY-MM-DD, UTC) the entry accepts findings. After it the findings come back and the expired-ignore rule reports the entry. Quote it (\"2027-06-30\") if your editor reads an unquoted date as a timestamp, which has no string type.",
                            ),
                        ),
                        ("pattern", s(r"^\d{4}-\d{2}-\d{2}$")),
                    ])),
                ),
            ])),
        ),
        ("required", strs(&["rule"])),
        ("anyOf", Json::Array(vec![req("file"), req("uses"), req("job"), req("step")])),
        ("additionalProperties", Json::Bool(false)),
    ])
}

fn online_options_schema() -> Obj {
    s_object(
        "Tunes the online checks. Every key is optional. The command line flags win over them.",
        obj([
            (
                "mode",
                j(s_enum(
                    "cache never uses the network and answers from the disk cache, strict makes the exit status 3 when a lookup is skipped, cache,strict is both. A mode other than the default also turns the online checks on, unless online is false.",
                    &["cache", "strict", "cache,strict"],
                )),
            ),
            (
                "api-url",
                j(s_str(
                    "The REST API URL of a GitHub Enterprise Server, like https://ghe.example.com/api/v3. A token is not sent to a host named here by the config file of a repository.",
                )),
            ),
            (
                "token-env",
                j(s_str(
                    "The name of the environment variable which holds the token. It is read before GITHUB_TOKEN and GH_TOKEN.",
                )),
            ),
            ("token-file", j(s_str("A file which holds the token."))),
            (
                "allow",
                j(s_strings(
                    "Look up only the repositories matching one of these owner/repo patterns (* is a wildcard within a part). Empty allows all.",
                )),
            ),
            (
                "deny",
                j(s_strings(
                    "Never look up the repositories matching one of these owner/repo patterns. It wins over allow.",
                )),
            ),
            (
                "cache-ttl",
                j(s_str(
                    "How long a cached answer is used without asking GitHub again, as a duration like 1h. 0s always revalidates. The default is 1h.",
                )),
            ),
            (
                "max-rate-limit-wait",
                j(s_str(
                    "The longest to wait for a rate limit to reset, as a duration like 30s. 0s never waits. The default is 30s.",
                )),
            ),
            (
                "retries",
                j(s_int_max(
                    &format!(
                        "How often a request is repeated after a server error or a secondary rate limit (at most {MAX_ONLINE_RETRIES}). The default is {DEFAULT_ONLINE_RETRIES}."
                    ),
                    MAX_ONLINE_RETRIES,
                )),
            ),
            (
                "concurrency",
                j(s_int_max(
                    &format!(
                        "How many requests are in flight at most (at most {MAX_ONLINE_IN_FLIGHT}; 0 is the default, {DEFAULT_ONLINE_IN_FLIGHT})."
                    ),
                    MAX_ONLINE_IN_FLIGHT,
                )),
            ),
            (
                "gh-cli",
                j(s_bool(
                    "Whether gh auth token is asked for a token when no variable or file has one. The default is true.",
                )),
            ),
            (
                "github-com-fallback",
                j(s_bool(
                    "On a GitHub Enterprise Server, also ask api.github.com about the repositories which the Server answers 404 for (actions synced with GitHub Connect). The names of those repositories are sent to github.com: list internal ones in deny. The default is false.",
                )),
            ),
            (
                "github-com-token-env",
                j(s_str(
                    "With github-com-fallback: the name of the environment variable which holds the token for api.github.com. It is read before GITHUB_COM_TOKEN. The token of the Server is never sent to github.com.",
                )),
            ),
            (
                "github-com-token-file",
                j(s_str("With github-com-fallback: a file which holds the token for api.github.com.")),
            ),
        ]),
        &[],
    )
}

/// `ruleSchema`: the value of one rule in "rules": a level, or a mapping of the level and the options.
fn rule_schema(r: &RuleInfo) -> Obj {
    let mut desc = format!("{} Group: {}. ", r.summary.trim(), r.group.as_str());
    if r.online {
        desc.push_str("Runs only with --online. ");
    } else {
        match r.profile {
            None => desc.push_str("Runs only when configured. "),
            Some(p) => desc.push_str(&format!("Profile: {}. ", p.as_str())),
        }
    }
    desc.push_str(&format!("Default level: {}. {}", r.default_level.as_str(), r.doc_url()));
    let mut opts = obj([("level", j(s_described_ref("The level of the rule: error, warn, info or off.", "severity")))]);
    for o in r.options {
        opts.insert(o.name.to_string(), j(option_schema(o)));
    }
    obj([
        ("description", s(&desc)),
        (
            "oneOf",
            Json::Array(vec![
                j(s_ref("level")),
                j(obj([("type", s("object")), ("properties", j(opts)), ("additionalProperties", Json::Bool(false))])),
            ]),
        ),
    ])
}

fn option_schema(o: &RuleOption) -> Obj {
    let mut sc = match o.kind {
        OptionKind::Int => {
            let mut sc = s_int(o.summary);
            if o.min > 0 {
                sc.insert("minimum".into(), Json::Int(o.min));
            }
            sc
        }
        OptionKind::Number => s_number(o.summary),
        OptionKind::Bool => s_bool(o.summary),
        OptionKind::Strings => s_strings(o.summary),
        OptionKind::StringMap => obj([
            ("type", s("object")),
            ("description", s(o.summary)),
            ("additionalProperties", j(obj([("type", s("string"))]))),
        ]),
    };
    let default = match o.default {
        OptionDefault::None => None,
        OptionDefault::Int(i) => Some(Json::Int(i)),
        OptionDefault::Number(f) => Some(Json::Float(f)),
        OptionDefault::Bool(b) => Some(Json::Bool(b)),
        OptionDefault::Strings(ss) => Some(strs(ss)),
        OptionDefault::StringMap(m) => Some(j(m.iter().map(|(k, v)| (k.to_string(), s(v))).collect())),
    };
    if let Some(d) = default {
        sc.insert("default".into(), d);
    }
    sc
}

/// `ConfigSchema`: the JSON Schema (draft-07) of the config file, indented, as `--print-config-schema` prints it.
pub fn config_schema() -> String {
    marshal_schema(config_schema_object())
}

fn config_schema_object() -> Obj {
    let rule_props: Obj = rules().iter().map(|r| (r.id.to_string(), j(rule_schema(r)))).collect();
    let ids = rule_ids();
    let providers_desc = format!(
        "The hosted-runner providers whose labels runs-on accepts without them being listed in labels: {}. Names are not case sensitive. Unset (or null) accepts all of them, an empty list none. It has no effect with strict-labels.",
        RUNNER_PROVIDER_NAMES.join(", ")
    );
    let branch_items = obj([
        ("type", s("string")),
        (
            "allOf",
            Json::Array(vec![
                j(obj([("pattern", s(r"^[^*?\[\]+!]+$"))])),
                j(obj([("pattern", s(r"^(?:[^$]|\$+(?:\{\$+)*(?:[^${]|\{[^{$]))*(?:\$+(?:\{\$+)*\{?)?$"))])),
            ]),
        ),
    ]);

    let mut props = obj([
        (
            "profile",
            j(obj([
                (
                    "description",
                    s(
                        "The set of rules which run: correctness (what actionlint checks and the bug detectors of arbitre), default (adds the security posture and policy rules worth failing a build on) or pedantic (adds the noisy and opinionated rules). Each profile includes the one before it. The --profile flag overrides it. The retired names strict and all mean pedantic.",
                    ),
                ),
                ("type", s("string")),
                (
                    "enum",
                    strs(&[
                        Profile::Correctness.as_str(),
                        Profile::Default.as_str(),
                        Profile::Pedantic.as_str(),
                        DEPRECATED_PROFILE_STRICT,
                        DEPRECATED_PROFILE_ALL,
                    ]),
                ),
                ("default", s(Profile::Default.as_str())),
            ])),
        ),
        (
            "extends",
            j(s_strings(
                "Config files to inherit from. Relative paths are resolved from the directory of this file. Later files win over earlier ones and this file wins over all of them.",
            )),
        ),
        (
            "rules",
            j(obj([
                ("type", s("object")),
                (
                    "description",
                    s(
                        "The level and the options of each rule by its rule ID. A rule which is not listed follows the profile. See https://arbitre.jdx.dev/rules",
                    ),
                ),
                ("properties", j(rule_props)),
                ("additionalProperties", Json::Bool(false)),
            ])),
        ),
        (
            "online",
            j(s_bool(
                "Turns on the checks which query the GitHub API for the files this configuration applies to, like the --online flag. The default is false: nothing uses the network.",
            )),
        ),
        (
            "strict-exit",
            j(s_bool(
                "Exit with status 1 for a finding of any level, not only for error, like the --strict-exit flag. The default is false.",
            )),
        ),
        ("online-options", j(online_options_schema())),
        (
            "baseline",
            j(obj([
                (
                    "description",
                    s(
                        "The baseline of accepted findings. auto (or true) applies .github/arbitre-baseline.json when the file exists, false or no value applies none, and any other value is the path of the baseline file relative to the repository root, which must exist. The --baseline flag overrides it.",
                    ),
                ),
                ("type", strs(&["string", "boolean"])),
            ])),
        ),
        (
            "self-hosted-runner",
            j(s_object(
                "Configuration for your self-hosted runners.",
                obj([
                    ("labels", j(s_strings("Label names of your self-hosted runners. Glob patterns are supported."))),
                    (
                        "strict-labels",
                        j(s_bool(
                            "When true, runs-on accepts only the labels listed in labels. The built-in labels are reported unless they are listed too. The default is false.",
                        )),
                    ),
                    (
                        "providers",
                        j(nullable_array(
                            &providers_desc,
                            obj([
                                ("type", s("string")),
                                ("pattern", s(&case_insensitive_alternatives(RUNNER_PROVIDER_NAMES))),
                            ]),
                        )),
                    ),
                ]),
                &[],
            )),
        ),
        (
            "config-variables",
            j(nullable_strings(
                "Names of the configuration variables of your repository or organization. When it is a list, the vars context is checked against it (an empty list allows none). null disables the check.",
            )),
        ),
        (
            "config-secrets",
            j(nullable_strings(
                "Names of the secrets of your repository or organization. When it is a list, the secrets context is checked against it (an empty list allows none; GITHUB_TOKEN is always allowed). null disables the check.",
            )),
        ),
        (
            "paths",
            j(obj([
                ("type", s("object")),
                (
                    "description",
                    s(
                        "Configuration for the files matching a glob pattern, relative to the repository root. The path separator is always /.",
                    ),
                ),
                (
                    "additionalProperties",
                    j(s_object(
                        "The configuration of the files matching the pattern.",
                        obj([(
                            "ignore",
                            j(s_strings(
                                "Rule IDs and regular expressions. A rule ID ignores all the findings of the rule, and a regular expression ignores the findings whose message matches it.",
                            )),
                        )]),
                        &[],
                    )),
                ),
            ])),
        ),
        (
            "ignores",
            j(s_array(
                "Findings to accept, matched by the rule and by where they are (file, job, step, uses) instead of by line, so they survive tools which rewrite the workflow. At least one of file, uses, job and step is required.",
                s_ignore(&ids),
            )),
        ),
        (
            "required-actions",
            j(s_array(
                "Actions or reusable workflows which must be used at least once in every checked workflow. The check is off when the list is empty.",
                s_object(
                    "A required action.",
                    obj([
                        (
                            "action",
                            j(s_str(
                                "The name of the action, like actions/checkout, without @version. A sub-path is part of the name. It is case-insensitive.",
                            )),
                        ),
                        (
                            "version",
                            j(s_str(
                                "The exact ref (tag, branch or commit SHA) which one use of the action must have. Any version is accepted when it is omitted.",
                            )),
                        ),
                    ]),
                    &["action"],
                ),
            )),
        ),
        (
            "required-checks",
            j(s_array(
                "The check names which branch protection or a ruleset requires. unreachable-required-check reports a name that no job reports, and a trigger filter that keeps GitHub from starting the job which reports it, so that the check stays pending.",
                s_object(
                    "A required check.",
                    obj([
                        (
                            "name",
                            j(obj([
                                ("type", s("string")),
                                ("pattern", s(r"\S")),
                                (
                                    "description",
                                    s(
                                        "The name of the check as GitHub shows it: the name of the job (or its ID), with the matrix values in parentheses, or \"caller / callee\" for a job of a reusable workflow. The comparison is exact.",
                                    ),
                                ),
                            ])),
                        ),
                        (
                            "events",
                            j(obj([
                                ("type", s("array")),
                                ("minItems", Json::Int(1)),
                                ("items", j(obj([("type", s("string")), ("enum", strs(REQUIRED_CHECK_EVENTS))]))),
                                (
                                    "description",
                                    s("The events the check is required for. The default is [pull_request]."),
                                ),
                            ])),
                        ),
                        (
                            "branches",
                            j(obj([
                                ("type", s("array")),
                                ("minItems", Json::Int(1)),
                                ("items", j(branch_items)),
                                (
                                    "description",
                                    s(
                                        "The literal names of the base branches the requirement protects, such as main. Without them the branch filters of the workflows are not judged.",
                                    ),
                                ),
                            ])),
                        ),
                    ]),
                    &["name"],
                ),
            )),
        ),
        (
            "assume-default-permissions",
            j(s_enum(
                "What to assume for a caller workflow which declares no permissions: restricted is GitHub's restricted default token, permissive is write on every scope except id-token. Unset assumes nothing.",
                &[ASSUME_DEFAULT_PERMISSIONS_RESTRICTED, ASSUME_DEFAULT_PERMISSIONS_PERMISSIVE],
            )),
        ),
        (
            "platform",
            j(s_enum(
                "The system which runs the workflows: github (the default), or forgejo or gitea, which also accept `uses: https://host/owner/repo@ref` for an action. That form stays an error on github.",
                &[PLATFORM_GITHUB, PLATFORM_FORGEJO, PLATFORM_GITEA],
            )),
        ),
        (
            "generated-files",
            j(obj([
                (
                    "description",
                    s(
                        "What to do with a file whose first comment says that a tool wrote it (DO NOT EDIT, automatically generated by ...): skip-policy (the default) does not report the rules of the policy and style groups there, report treats it like any other file, skip reports nothing.",
                    ),
                ),
                ("type", s("string")),
                ("enum", strs(&[GENERATED_FILES_REPORT, GENERATED_FILES_SKIP_POLICY, GENERATED_FILES_SKIP])),
                ("default", s(GENERATED_FILES_SKIP_POLICY)),
            ])),
        ),
        (
            "shellcheck",
            j(s_object(
                "How shellcheck is run for the scripts of run steps. By default it runs with --norc.",
                obj([
                    (
                        "rcfile",
                        j(s_str(
                            "A shellcheckrc file to read instead of --norc. A relative path is resolved from the repository root. The file must exist. A config file of the repository can name only a file inside the repository.",
                        )),
                    ),
                    (
                        "args",
                        j(s_strings(
                            "More arguments for shellcheck, one option per item with its value attached, such as --exclude=SC2129. The options arbitre sets itself (--format, --color, --shell, --norc, --rcfile, --version, --wiki-link-count) and file names are errors.",
                        )),
                    ),
                    (
                        "enable",
                        j(s_strings(
                            "Optional checks of shellcheck to turn on (--enable=NAME,...), such as avoid-nullary-conditions, or all.",
                        )),
                    ),
                    (
                        "reenable",
                        j(s_array(
                            "Codes which arbitre excludes by default to report again, such as SC1091. Each is removed from the built-in exclusion list and every other check stays on, unlike shellcheck's --include, which reports only the codes it names.",
                            obj([("type", s("string")), ("enum", strs(SHELLCHECK_DEFAULT_EXCLUDES))]),
                        )),
                    ),
                ]),
                &[],
            )),
        ),
        (
            "update",
            j(s_object(
                "Configuration of `arbitre update`, which checks the external actions and reusable workflows for newer releases and pins them. The command-line options override it.",
                obj([
                    (
                        "cooldown-days",
                        j(s_int(
                            "Use only releases at least this many days old. 0 (the default) turns the restriction off. A reference is never moved to an older version to satisfy it.",
                        )),
                    ),
                    (
                        "freeze",
                        j(s_bool(
                            "Pin each reference to the full commit SHA of its release, with the version in a comment (`# v1.4.0`).",
                        )),
                    ),
                    (
                        "include-tags",
                        j(s_globs(
                            "A glob pattern or a list of them. Only releases whose tag matches one are eligible. Braces expand (`v{1,2}.*`).",
                        )),
                    ),
                    (
                        "exclude-tags",
                        j(s_globs(
                            "A glob pattern or a list of them. Releases whose tag matches one are not eligible, whatever include-tags says. Braces expand (`*-{alpha,beta,rc}*`).",
                        )),
                    ),
                    (
                        "exclude-prereleases",
                        j(s_bool("Leave out the releases which GitHub marks as prereleases, whatever their tag says.")),
                    ),
                    (
                        "require-immutable-releases",
                        j(s_bool(
                            "Accept only published GitHub releases marked immutable. A tag without a release, or with a mutable one, is not eligible and there is no fallback to tags.",
                        )),
                    ),
                ]),
                &[],
            )),
        ),
        (
            "fix",
            j(s_object(
                "Configuration of --fix.",
                obj([(
                    "rules",
                    j(s_array(
                        "Apply only the fixes of these rules, like --fix-rules (which overrides it). All fixes are applied when the list is empty.",
                        obj([("type", s("string")), ("enum", strs(&ids))]),
                    )),
                )]),
                &[],
            )),
        ),
        // Deprecated keys. They still work and are translated into rules: arbitre --migrate-config rewrites them.
        (
            "timeout-minutes",
            j(s_deprecated(s_object(
                "Deprecated: use the missing-timeout and timeout-too-long rules.",
                obj([
                    ("required", j(s_bool("Deprecated: enables missing-timeout."))),
                    ("max", j(s_number("Deprecated: the max option of timeout-too-long."))),
                ]),
                &[],
            ))),
        ),
        ("require-commit-hash", j(s_deprecated(s_bool("Deprecated: turn on the unpinned-uses rule.")))),
        ("require-permissions", j(s_deprecated(s_bool("Deprecated: turn on the missing-permissions rule.")))),
        (
            "require-checkout-before-local-action",
            j(s_deprecated(s_bool("Deprecated: turn on the local-action-checkout rule."))),
        ),
        (
            "require-expression-wrapping",
            j(s_deprecated(s_bool("Deprecated: turn on the require-expression-wrapping rule."))),
        ),
        ("check-falsy-ternary", j(s_deprecated(s_bool("Deprecated: turn on the unsound-ternary rule.")))),
        ("check-workflow-run-names", j(s_deprecated(s_bool("Deprecated: turn on the workflow-run-names rule.")))),
        ("require-shell", j(s_deprecated(s_bool("Deprecated: turn on the require-shell rule.")))),
        ("max-run-lines", j(s_deprecated(s_int("Deprecated: the max option of the max-run-lines rule.")))),
    ]);

    // A key with no value (`rules:` followed only by comments, which --init-config writes) is null, and the parser
    // reads it as not set.
    for p in props.values_mut() {
        if let Json::Object(members) = p {
            let mut o: Obj = std::mem::take(members).into_iter().collect();
            nullable(&mut o);
            *p = j(o);
        }
    }

    obj([
        ("$schema", s(SCHEMA_DRAFT)),
        ("$id", s(CONFIG_SCHEMA_URL)),
        ("title", s("arbitre configuration")),
        (
            "description",
            s(
                "The configuration file of arbitre, .github/arbitre.yaml. Generated from the rule registry by `arbitre --print-config-schema`. See https://arbitre.jdx.dev/config",
            ),
        ),
        ("type", strs(&["object", "null"])),
        ("additionalProperties", Json::Bool(false)),
        ("properties", j(props)),
        (
            "definitions",
            j(obj([
                (
                    "severity",
                    j(obj([
                        ("description", s("The level of a rule: error (fails the run), warn, info or off.")),
                        ("type", s("string")),
                        ("enum", strs(LEVEL_VALUES)),
                    ])),
                ),
                (
                    "level",
                    j(obj([
                        (
                            "description",
                            s(
                                "The value of a rule: a level (error, warn, info or off), true for the default level of the rule, or false for off.",
                            ),
                        ),
                        ("oneOf", Json::Array(vec![j(s_ref("severity")), j(obj([("type", s("boolean"))]))])),
                    ])),
                ),
            ])),
        ),
    ])
}

/// `noFixCodes`.
fn no_fix_codes() -> Vec<&'static str> {
    [
        NoFixCode::OptionRequired,
        NoFixCode::OptionInvalid,
        NoFixCode::OnlineRequired,
        NoFixCode::LookupFailed,
        NoFixCode::UnsupportedShape,
        NoFixCode::NeedsJudgment,
        NoFixCode::UnsafeEdit,
        NoFixCode::EditConflict,
        NoFixCode::InvalidEdit,
    ]
    .iter()
    .map(|c| c.as_str())
    .collect()
}

/// `OutputSchema`: the JSON Schema (draft-07) of the findings of `--format json` and `--format jsonl`, as
/// `--print-output-schema` prints it.
pub fn output_schema() -> String {
    marshal_schema(output_schema_object())
}

fn output_schema_object() -> Obj {
    let pos_int = |d: &str| {
        let mut o = s_type(d, "integer");
        o.insert("minimum".into(), Json::Int(1));
        j(o)
    };
    let st = |d: &str| j(s_str(d));
    let finding = obj([
        ("type", s("object")),
        ("description", s("One finding.")),
        (
            "properties",
            j(obj([
                ("message", st("The message of the finding.")),
                (
                    "filepath",
                    st(
                        "The path of the file, relative to the working directory when possible. It is <stdin> for the input of stdin without a name, or the value of --stdin-filename.",
                    ),
                ),
                ("line", pos_int("The line where the finding starts (1-based).")),
                ("column", pos_int("The column where the finding starts (1-based, counted in Unicode code points).")),
                (
                    "end_line",
                    pos_int(
                        "The line where the region of the finding ends. It is equal to line unless the region spans several lines.",
                    ),
                ),
                (
                    "end_column",
                    pos_int(
                        "The column of the last character of the indicator in snippet, counted in Unicode code points like column, not in display width. It equals column when no indicator can be shown. It is not the exclusive end of the region.",
                    ),
                ),
                (
                    "kind",
                    st(
                        "The legacy name of the checker which reported the finding. Several rules share a kind, and it is not always a rule ID. Legacy: use id.",
                    ),
                ),
                (
                    "id",
                    st(
                        "The stable ID of the rule, like unpinned-uses. See https://arbitre.jdx.dev/rules. A custom rule has its name as ID.",
                    ),
                ),
                ("severity", j(s_enum("The level of the finding.", &["error", "warn", "info"]))),
                (
                    "snippet",
                    st("The lines of the source with the indicator (^~~~) under the region. It is omitted when empty."),
                ),
                (
                    "doc_url",
                    j(obj([
                        ("type", s("string")),
                        ("format", s("uri")),
                        ("description", s("The documentation of the rule. It is omitted for custom rules.")),
                    ])),
                ),
                (
                    "fix",
                    j(obj([
                        ("type", s("object")),
                        ("description", s("The automatic fix. It is omitted when the finding has none.")),
                        (
                            "properties",
                            j(obj([
                                ("description", st("What applying the fix does.")),
                                (
                                    "unsafe",
                                    j(s_bool(
                                        "The fix may change the behavior of the workflow, so --fix applies it only with --fix=unsafe. It is omitted when false.",
                                    )),
                                ),
                                (
                                    "edits",
                                    j(s_array(
                                        "The replacements, which do not overlap.",
                                        obj([
                                            ("type", s("object")),
                                            (
                                                "properties",
                                                j(obj([
                                                    (
                                                        "start",
                                                        j(s_int("The byte offset where the replaced range starts.")),
                                                    ),
                                                    ("end", j(s_int("The byte offset just after the replaced range."))),
                                                    ("new_text", st("The text put in place of the range.")),
                                                ])),
                                            ),
                                            ("required", strs(&["start", "end", "new_text"])),
                                        ]),
                                    )),
                                ),
                            ])),
                        ),
                        ("required", strs(&["description", "edits"])),
                    ])),
                ),
                (
                    "events",
                    j(s_strings(
                        "The sorted names of the events which trigger the workflow. Only with --finding-context, and for a workflow.",
                    )),
                ),
                (
                    "permissions",
                    j(obj([
                        ("type", s("object")),
                        (
                            "description",
                            s(
                                "The permissions of the token of the job the finding is in, scope to read, write, none or unknown (an expression decides it); the scope * is read-all, write-all, an empty mapping (none) or an expression (unknown). Only with --finding-context, and when the file configures them.",
                            ),
                        ),
                        ("additionalProperties", j(obj([("type", s("string"))]))),
                    ])),
                ),
                (
                    "no_fix",
                    j(obj([
                        ("type", s("object")),
                        (
                            "description",
                            s(
                                "Why a finding which the rule can fix has no fix. It is omitted when the finding has a fix or is advice only.",
                            ),
                        ),
                        (
                            "properties",
                            j(obj([
                                (
                                    "code",
                                    j(obj([
                                        ("type", s("string")),
                                        ("description", s("The machine-readable reason.")),
                                        ("enum", strs(&no_fix_codes())),
                                    ])),
                                ),
                                ("reason", st("The explanation for a person.")),
                                (
                                    "option",
                                    st(
                                        "The rule option to configure, as rule-id.option, for option-required and option-invalid.",
                                    ),
                                ),
                            ])),
                        ),
                        ("required", strs(&["code", "reason"])),
                    ])),
                ),
            ])),
        ),
        ("required", strs(&["message", "line", "column", "end_line", "end_column", "kind", "id", "severity"])),
    ]);
    obj([
        ("$schema", s(SCHEMA_DRAFT)),
        ("$id", s(OUTPUT_SCHEMA_URL)),
        ("title", s("arbitre findings")),
        (
            "description",
            s(
                "The output of `arbitre --format json`: an array of findings. `--format jsonl` prints one finding per line, each valid against #/definitions/finding. Fields are never removed or renamed within a major version; new fields can appear, so readers must ignore the fields they do not know. Generated by `arbitre --print-output-schema`.",
            ),
        ),
        ("type", s("array")),
        ("items", j(s_ref("finding"))),
        ("definitions", j(obj([("finding", j(finding))]))),
    ])
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn config_schema_matches_v2() {
        let want = include_str!("../../../schema/arbitre-config.json");
        let have = config_schema();
        if have != want {
            let line = have.lines().zip(want.lines()).position(|(a, b)| a != b);
            panic!("the config schema differs from schema/arbitre-config.json at line {line:?}");
        }
    }

    #[test]
    fn output_schema_matches_v2() {
        assert_eq!(output_schema(), include_str!("../../../schema/arbitre-output.json"));
    }

    /// The member at the path of keys.
    fn sub<'a>(v: &'a Json, path: &[&str]) -> &'a Json {
        path.iter().fold(v, |v, k| match v {
            Json::Object(m) => &m.iter().find(|(n, _)| n == k).unwrap_or_else(|| panic!("no {k} in {path:?}")).1,
            _ => panic!("{k} of {path:?} is not in an object"),
        })
    }

    fn keys_of(v: &Json) -> Vec<String> {
        match v {
            Json::Object(m) => m.iter().map(|(k, _)| k.clone()).collect(),
            _ => panic!("not an object"),
        }
    }

    fn sorted(ks: &[&str]) -> Vec<String> {
        let mut v: Vec<String> = ks.iter().map(|k| k.to_string()).collect();
        v.sort();
        v
    }

    #[test]
    fn config_schema_knows_the_keys_of_the_parser() {
        let root = j(config_schema_object());
        assert_eq!(keys_of(sub(&root, &["properties"])), sorted(crate::rules::CONFIG_TOP_KEYS));
        for (path, keys) in [
            (&["properties", "self-hosted-runner", "properties"][..], &["labels", "strict-labels", "providers"][..]),
            (&["properties", "fix", "properties"], &["rules"]),
            (&["properties", "update", "properties"], crate::update::UPDATE_CONFIG_KEYS),
            (&["properties", "shellcheck", "properties"], crate::shellcheck::SHELLCHECK_CONFIG_KEYS),
            (&["properties", "online-options", "properties"], crate::online::ONLINE_OPTIONS_KEYS),
            (&["properties", "paths", "additionalProperties", "properties"], &["ignore"]),
            (&["properties", "ignores", "items", "properties"], crate::ignores::CONFIG_IGNORE_KEYS),
            (&["properties", "required-actions", "items", "properties"], crate::required::REQUIRED_ACTION_KEYS),
            (&["properties", "required-checks", "items", "properties"], crate::required::REQUIRED_CHECK_KEYS),
            (&["properties", "timeout-minutes", "properties"], &["required", "max"]),
        ] {
            assert_eq!(keys_of(sub(&root, path)), sorted(keys), "{path:?}");
        }
    }

    #[test]
    fn config_schema_has_every_rule_and_option() {
        let root = j(config_schema_object());
        let rs = sub(&root, &["properties", "rules", "properties"]);
        assert_eq!(keys_of(rs), rule_ids());
        for r in rules() {
            let Json::Array(alts) = sub(rs, &[r.id, "oneOf"]) else { panic!("{}: no oneOf", r.id) };
            let mut want = vec!["level"];
            want.extend(r.options.iter().map(|o| o.name));
            assert_eq!(keys_of(sub(&alts[1], &["properties"])), sorted(&want), "{}", r.id);
        }
        let Json::Array(ids) = sub(&root, &["properties", "fix", "properties", "rules", "items", "enum"]) else {
            panic!("no enum")
        };
        assert_eq!(ids.len(), rules().len());
    }

    /// A property without a description shows nothing when an editor hovers over it.
    #[test]
    fn schema_properties_are_described() {
        fn walk(path: &str, n: &Json) {
            let Json::Object(m) = n else { return };
            let get = |k: &str| m.iter().find(|(n, _)| n == k).map(|(_, v)| v);
            if let Some(Json::Object(props)) = get("properties") {
                for (k, p) in props {
                    let desc = match p {
                        Json::Object(pm) => pm.iter().find(|(n, _)| n == "description").map(|(_, v)| v.clone()),
                        _ => None,
                    };
                    assert!(
                        matches!(desc, Some(Json::Str(d)) if !d.trim().is_empty()),
                        "{path}.{k} has no description"
                    );
                    walk(&format!("{path}.{k}"), p);
                }
            }
            for k in ["items", "additionalProperties"] {
                if let Some(v) = get(k) {
                    walk(&format!("{path}.{k}"), v);
                }
            }
            if let Some(Json::Array(one)) = get("oneOf") {
                for (i, o) in one.iter().enumerate() {
                    walk(&format!("{path}.oneOf[{i}]"), o);
                }
            }
        }
        walk("$", &j(config_schema_object()));
        walk("$", sub(&j(output_schema_object()), &["definitions", "finding"]));
    }

    #[test]
    fn init_config_points_to_the_schema() {
        assert!(
            crate::default_config_file().starts_with(&format!("# yaml-language-server: $schema={CONFIG_SCHEMA_URL}\n"))
        );
    }

    #[test]
    fn case_insensitive_alternatives_like_go() {
        assert_eq!(case_insensitive_alternatives(&["ab", "c-1"]), "^([aA][bB]|[cC]-1)$");
    }
}
