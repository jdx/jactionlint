//! Which values of a row of a matrix certainly have a job (matrix_survival.go), for the checks that look at what a
//! job runs on (runner-label-concat, macos-gnu-flags). See the comment of matrix_survival.go for the model: the base
//! is the cross product of the rows, an `exclude` entry removes the combinations it matches (the unknown "may
//! match"), and what `include` adds never comes back to a row.

use std::collections::{BTreeSet, HashMap, HashSet};
use std::sync::LazyLock;

use jactionlint_core::gofmt::{go_equal_fold, go_parse_float, go_to_lower};
use jactionlint_workflow::ast::{Matrix, MatrixCombination, RawYamlValue, contains_expression};
use regex::Regex;

/// `matrixSurvivalMaxCombinations`: bounds the cross product that [`surviving_row_values`] enumerates.
pub const MATRIX_SURVIVAL_MAX_COMBINATIONS: usize = 4096;

/// `yamlCoreNumberRe` (rule_runner_label_concat.go): the scalars that the YAML 1.2 core schema reads as numbers (GitHub
/// does: YamlObjectReader of the runner): decimal integers and floats, 0o octal and 0x hexadecimal.
pub static YAML_CORE_NUMBER_RE: LazyLock<Regex> = LazyLock::new(|| {
    Regex::new(r"^(?:[-+]?(?:\.[0-9]+|[0-9]+(?:\.[0-9]*)?)(?:[eE][-+]?[0-9]+)?|0o[0-7]+|0x[0-9a-fA-F]+)$").unwrap()
});

/// `yamlCoreSpecialNumberRe`: infinity and NaN.
pub static YAML_CORE_SPECIAL_NUMBER_RE: LazyLock<Regex> =
    LazyLock::new(|| Regex::new(r"^(?:[-+]?\.(?:inf|Inf|INF)|\.(?:nan|NaN|NAN))$").unwrap());

/// One value of a row for the enumeration (`rowSlot`): a known string, an object or an array (which only an object or
/// an array filter can equal), or any value (unknown).
#[derive(Debug, Clone, Copy)]
enum RowSlot<'a> {
    Str(&'a str),
    Obj,
    Any,
}

/// `survivingRowValues`: the indexes in `rows[name].values` of the values of the row that certainly have a job. Go
/// returns the set of the values themselves. All the values without an expression when nothing is excluded.
pub fn surviving_row_values(m: &Matrix, name: &str) -> BTreeSet<usize> {
    let mut out = BTreeSet::new();
    let Some(row) = m.rows.as_ref().and_then(|r| r.get(name)) else { return out };
    if row.expression.is_some() {
        return out; // the values of a row which is an expression are not known
    }
    let cands: Vec<(usize, &str)> = row
        .values
        .iter()
        .enumerate()
        .filter_map(|(i, v)| match v {
            RawYamlValue::String { value, .. } if !contains_expression(value) => Some((i, value.as_str())),
            _ => None,
        })
        .collect();
    let Some(exclude) = &m.exclude else {
        out.extend(cands.iter().map(|c| c.0));
        return out;
    };
    if exclude.combinations.is_empty() && exclude.expression.is_none() {
        out.extend(cands.iter().map(|c| c.0));
        return out;
    }
    if exclude.expression.is_some() || exclude.combinations.iter().any(|e| e.expression.is_some()) {
        return out;
    }
    // The slots of the other rows
    let mut slots: Vec<(&str, Vec<RowSlot<'_>>)> = Vec::new();
    let mut size = 1usize;
    for (k, r) in m.rows.iter().flatten() {
        if k == name {
            continue;
        }
        let ss: Vec<RowSlot<'_>> = if r.expression.is_some() {
            vec![RowSlot::Any]
        } else {
            r.values
                .iter()
                .map(|v| match v {
                    RawYamlValue::String { value, .. } if contains_expression(value) => RowSlot::Any,
                    RawYamlValue::String { value, .. } => RowSlot::Str(value),
                    _ => RowSlot::Obj,
                })
                .collect()
        };
        if ss.is_empty() {
            return out; // no combination at all
        }
        size = size.saturating_mul(ss.len());
        slots.push((k, ss));
        if size > MATRIX_SURVIVAL_MAX_COMBINATIONS {
            return out;
        }
    }
    let index: HashMap<&str, usize> = slots.iter().enumerate().map(|(i, (k, _))| (*k, i)).collect();
    for (i, cand) in cands {
        let mut combo = vec![0; slots.len()];
        loop {
            if !entry_may_match(&exclude.combinations, name, RowSlot::Str(cand), &index, &slots, &combo) {
                out.insert(i);
                break;
            }
            // Next combination of the other rows
            let mut j = 0;
            while j < combo.len() {
                combo[j] += 1;
                if combo[j] < slots[j].1.len() {
                    break;
                }
                combo[j] = 0;
                j += 1;
            }
            if j == combo.len() {
                break;
            }
        }
    }
    out
}

/// How an `include` entry matches a combination of the rows.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum IncludeMatch {
    No,
    May,
    Yes,
}

/// The bound of the work of [`overwritten_include_values`]: combinations of the rows times `include` entries.
const OVERWRITE_MAX_WORK: usize = 1 << 20;

/// The indexes in `include` of the entries whose value of the key `name` certainly no job has.
///
/// GitHub adds an `include` entry to every combination of the rows whose values it does not change, and makes a new
/// job of it only when it matches none. What an entry adds to a combination, a later entry added to the same
/// combination replaces: with `os: [ubuntu]` and the entries `{version: wrong}` and `{version: latest}`, the one job
/// has `version: latest`. An entry is returned when it is added to some combination, and every combination it may be
/// added to certainly gets a later entry with `name`.
///
/// Only a key which is not a row can be replaced (a row value is never changed: an entry with another value is a new
/// job). Nothing is returned when the matrix is not fully known: an expression, an `exclude` (which can leave an entry
/// with no combination, so a new job), a row value which is not a scalar, or more combinations than the bound. An entry
/// matches a combination certainly only when its value has the same text and the same type (`'1'` is a string, `1` a
/// number, which GitHub may take for different values).
pub fn overwritten_include_values(m: &Matrix, name: &str) -> HashSet<usize> {
    let mut out = HashSet::new();
    let Some(include) = &m.include else { return out };
    let Some(rows) = &m.rows else { return out };
    if m.expression.is_some() || include.expression.is_some() || rows.is_empty() {
        return out;
    }
    if m.exclude.as_ref().is_some_and(|e| e.expression.is_some() || !e.combinations.is_empty()) {
        return out;
    }
    if rows.keys().any(|k| go_equal_fold(k, name)) {
        return out;
    }
    let mut keys: Vec<String> = Vec::with_capacity(rows.len());
    let mut values: Vec<Vec<(&str, ScalarKind)>> = Vec::with_capacity(rows.len());
    let mut size = 1usize;
    for (k, r) in rows {
        if r.expression.is_some() || r.values.is_empty() {
            return out;
        }
        let mut vs = Vec::with_capacity(r.values.len());
        for v in &r.values {
            match v {
                RawYamlValue::String { value, string_tag, .. } if !contains_expression(value) => {
                    vs.push((value.as_str(), tagged_scalar_kind(value, *string_tag)))
                }
                _ => return out,
            }
        }
        size = size.saturating_mul(vs.len());
        keys.push(go_to_lower(k));
        values.push(vs);
    }
    let entries = &include.combinations;
    if size > MATRIX_SURVIVAL_MAX_COMBINATIONS || size.saturating_mul(entries.len()) > OVERWRITE_MAX_WORK {
        return out;
    }
    let sets_name = |e: &MatrixCombination| e.assigns.iter().flatten().any(|(k, _)| go_equal_fold(k, name));
    // How the entry matches each combination, by the index of the combination (the first row varies fastest)
    let matches = |e: &MatrixCombination| -> Vec<IncludeMatch> {
        let mut constraints: Vec<(usize, &RawYamlValue)> = Vec::new();
        for (k, a) in e.assigns.iter().flatten() {
            let k = go_to_lower(k);
            if let Some(r) = keys.iter().position(|rk| *rk == k) {
                constraints.push((r, &a.value));
            }
        }
        let mut out = Vec::with_capacity(size);
        let mut digits = vec![0usize; values.len()];
        for _ in 0..size {
            let mut m = IncludeMatch::Yes;
            for &(r, v) in &constraints {
                let (row, row_kind) = values[r][digits[r]];
                let c = match v {
                    RawYamlValue::String { value, .. } if contains_expression(value) => IncludeMatch::May,
                    RawYamlValue::String { value, string_tag, .. }
                        if value == row && tagged_scalar_kind(value, *string_tag) == row_kind =>
                    {
                        IncludeMatch::Yes
                    }
                    // The same text with another type (`'1'` and `1`) may be another value
                    RawYamlValue::String { value, .. } if value == row || scalars_may_be_equal(value, row) => {
                        IncludeMatch::May
                    }
                    _ => IncludeMatch::No, // another string, or an object or an array, which no string equals
                };
                if c == IncludeMatch::No {
                    m = IncludeMatch::No;
                    break;
                }
                if c == IncludeMatch::May {
                    m = IncludeMatch::May;
                }
            }
            out.push(m);
            for (d, vs) in digits.iter_mut().zip(&values) {
                *d += 1;
                if *d < vs.len() {
                    break;
                }
                *d = 0;
            }
        }
        out
    };
    // The last entry with `name` which is certainly added to each combination
    let mut last: Vec<Option<usize>> = vec![None; size];
    for (i, e) in entries.iter().enumerate() {
        if e.expression.is_some() || !sets_name(e) {
            continue;
        }
        for (c, m) in matches(e).into_iter().enumerate() {
            if m == IncludeMatch::Yes {
                last[c] = Some(i);
            }
        }
    }
    for (i, e) in entries.iter().enumerate() {
        if e.expression.is_some() || !sets_name(e) {
            continue;
        }
        let ms = matches(e);
        let added = ms.contains(&IncludeMatch::Yes);
        let replaced = ms.iter().zip(&last).all(|(m, l)| *m == IncludeMatch::No || l.is_some_and(|l| l > i));
        if added && replaced {
            out.insert(i);
        }
    }
    out
}

/// `entryMayMatch`: one of the `exclude` entries may match the combination: the candidate for the row `name` and the
/// slots of the other rows chosen by `combo`.
fn entry_may_match(
    entries: &[MatrixCombination],
    name: &str,
    cand: RowSlot<'_>,
    index: &HashMap<&str, usize>,
    slots: &[(&str, Vec<RowSlot<'_>>)],
    combo: &[usize],
) -> bool {
    entries.iter().any(|e| {
        e.assigns.iter().flatten().all(|(k, a)| {
            let k = go_to_lower(k);
            let slot = if k == name {
                cand
            } else {
                match index.get(k.as_str()) {
                    Some(&i) => slots[i].1[combo[i]],
                    None => return false, // a key that is not in the base cannot match
                }
            };
            filter_may_equal(&a.value, slot)
        })
    })
}

/// `filterMayEqual`: the value of an `exclude` entry may equal the value of a combination.
fn filter_may_equal(filter: &RawYamlValue, slot: RowSlot<'_>) -> bool {
    let s = match (slot, filter) {
        (RowSlot::Any, _) => return true,
        (_, RawYamlValue::String { value, .. }) => value,
        (slot, _) => return matches!(slot, RowSlot::Obj),
    };
    if contains_expression(s) {
        return true;
    }
    match slot {
        RowSlot::Str(v) => scalars_may_be_equal(s, v),
        _ => false,
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum ScalarKind {
    String,
    Null,
    Bool,
    Number,
}

/// `scalarsMayBeEqual`: the texts may be taken by GitHub as the same value (YAML 1.2 core schema): the same text in any
/// case, or the same kind of scalar with the same value (0x10 and 16, 1.0 and 1, .inf and +.inf, True and true, null
/// and ~). A number that cannot be read, or a NaN, may equal any number.
pub fn scalars_may_be_equal(a: &str, b: &str) -> bool {
    if go_equal_fold(a, b) {
        return true;
    }
    let (ka, va, oka) = yaml_core_scalar(a);
    let (kb, vb, okb) = yaml_core_scalar(b);
    if ka != kb {
        return false;
    }
    match ka {
        ScalarKind::String => false,
        ScalarKind::Number => !oka || !okb || va == vb,
        ScalarKind::Bool => va == vb,
        ScalarKind::Null => true,
    }
}

/// The kind of a scalar of a matrix: a string when the YAML parser resolved it with the `!!str` tag (quoted, a block
/// scalar or tagged), otherwise the kind its text has in the YAML 1.2 core schema.
fn tagged_scalar_kind(value: &str, string_tag: bool) -> ScalarKind {
    if string_tag { ScalarKind::String } else { yaml_core_scalar(value).0 }
}

/// `yamlCoreScalar`: the kind of the scalar and, for a number, its value. The boolean is false for a number that could
/// not be read, or that is NaN.
fn yaml_core_scalar(s: &str) -> (ScalarKind, f64, bool) {
    match s {
        "null" | "Null" | "NULL" | "~" => return (ScalarKind::Null, 0.0, true),
        "true" | "True" | "TRUE" => return (ScalarKind::Bool, 1.0, true),
        "false" | "False" | "FALSE" => return (ScalarKind::Bool, 0.0, true),
        _ => {}
    }
    if YAML_CORE_SPECIAL_NUMBER_RE.is_match(s) {
        if go_to_lower(s).contains("nan") {
            return (ScalarKind::Number, 0.0, false);
        }
        return (ScalarKind::Number, if s.starts_with('-') { f64::NEG_INFINITY } else { f64::INFINITY }, true);
    }
    if s.starts_with("0x") || s.starts_with("0o") {
        if YAML_CORE_NUMBER_RE.is_match(s) {
            let radix = if s.starts_with("0x") { 16 } else { 8 };
            return match i64::from_str_radix(&s[2..], radix) {
                Ok(n) => (ScalarKind::Number, n as f64, true),
                Err(_) => (ScalarKind::Number, 0.0, false),
            };
        }
    } else if YAML_CORE_NUMBER_RE.is_match(s) {
        return match go_parse_float(s) {
            Ok(f) => (ScalarKind::Number, f, true),
            Err(_) => (ScalarKind::Number, 0.0, false),
        };
    }
    (ScalarKind::String, 0.0, true)
}

#[cfg(test)]
mod tests;
