//! Internal crate of [jactionlint](https://github.com/jdx/jactionlint): automatic fixes.
//!
//! It has no stability promise: everything here may change in any release.
//!
//! It holds the parts of the fixes which do not need the linter: the helpers which put text into YAML
//! (fix_scalar.go, [`scalar`]) and find where lines go (fix_source.go, [`source`]), the check of a fixed file
//! (fix_verify.go, [`verify`]), the unified diff (fix_diff.go, [`diff`]), the choice and the application of the fixes
//! of a pass ([`engine`], fix.go) and the writing of a fixed file ([`write`]). The passes which lint the file again,
//! `--fix`, `--diff` and `jactionlint update` are in the `jactionlint` crate, which has the linter; the rules attach
//! their fixes with these helpers.

pub mod diff;
pub mod engine;
pub mod scalar;
pub mod source;
pub mod verify;
pub mod write;

pub use diff::unified_diff;
pub use engine::{FixMode, apply_edits, apply_fixes, plan_fixes};
pub use scalar::{SiteIndex, YamlContext, YamlSite, render_yaml_value, yaml_site_at};
pub use source::SrcDoc;
pub use verify::verify_fix;
