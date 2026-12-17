//! The port of generated_files.go: the files which a tool wrote, whose findings nobody can act on in the file. Which
//! files are generated is in `jactionlint_rules::support::generated`, since the rule unmatched-paths-filter asks too.

use jactionlint_config::registry::{RuleGroup, lookup_rule};
use jactionlint_config::{GENERATED_FILES_REPORT, GENERATED_FILES_SKIP};
use jactionlint_core::Error;
pub(crate) use jactionlint_rules::support::generated::is_generated_source;

/// `dropForGeneratedFile`: without the findings that nobody can act on in a file which a tool wrote, as the mode of
/// "generated-files" says.
pub(crate) fn drop_for_generated_file(errs: Vec<Error>, mode: &str) -> Vec<Error> {
    match mode {
        GENERATED_FILES_REPORT => errs,
        GENERATED_FILES_SKIP => Vec::new(),
        _ => errs
            .into_iter()
            .filter(|e| {
                lookup_rule(&e.id).is_none_or(|info| info.group != RuleGroup::Policy && info.group != RuleGroup::Style)
            })
            .collect(),
    }
}
