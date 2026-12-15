//! The built-in replacements of actions that a local run cannot run as they are (shims.go, shim_cache.go):
//! actions/checkout, the artifact actions and actions/cache.
//!
//! Not ported yet: no action is replaced.

use std::collections::BTreeMap;

use jactionlint_workflow::ast::Step;
use jactionlint_workflow::uses::UsesRef;

use crate::engine::Engine;
use crate::job::{JobRun, StepResult};
use crate::printer::Label;
use crate::step::{Effects, Emit};

/// `shim`: runs a step in place of an action. None when the shim does not handle the step after all.
pub(crate) type Shim = fn(
    &mut JobRun,
    &Label,
    &Step,
    &BTreeMap<String, String>,
    &Emit,
    &dyn Fn(&str),
) -> Option<(StepResult, Option<Effects>)>;

/// `shimFor`: the built-in replacement of an action, if it has one and it is not turned off.
pub(crate) fn shim_for(_e: &Engine, _r: &UsesRef) -> Option<Shim> {
    None
}
