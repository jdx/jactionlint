//! `pinFixError` of online_pin.go: why a fix which needs the online checks (the pins of `unpinned-uses` and
//! `unpinned-images`, the comment of missing-version-comment) cannot be built, and the reason shown with the finding.

use std::fmt;

use jactionlint_core::{NoFix, NoFixCode};
use jactionlint_github::{GhError, Sentinel};

/// Why a pin fix cannot be built.
#[derive(Clone, Debug, PartialEq)]
pub enum PinFixError {
    /// `pinFixError`: the reason shown with the finding, and the error of the lookup behind it, if any.
    Reason { code: NoFixCode, msg: String, err: Option<GhError> },
    /// A lookup which failed, with no reason of its own.
    Lookup(GhError),
    /// `errNotAnImage`: a `uses:` value which is an action, whose fix is the pin fix and not the one of an image.
    NotAnImage,
}

impl PinFixError {
    /// A reason with its code, without an error behind it.
    pub fn new(code: NoFixCode, msg: impl Into<String>) -> PinFixError {
        PinFixError::Reason { code, msg: msg.into(), err: None }
    }

    /// A reason with the failed lookup behind it.
    pub fn with_err(code: NoFixCode, msg: impl Into<String>, err: GhError) -> PinFixError {
        PinFixError::Reason { code, msg: msg.into(), err: Some(err) }
    }

    /// `errors.Is` of the error of the lookup.
    pub fn is(&self, s: Sentinel) -> bool {
        match self {
            PinFixError::Reason { err: Some(e), .. } | PinFixError::Lookup(e) => e.is(s),
            _ => false,
        }
    }
}

impl fmt::Display for PinFixError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            PinFixError::Reason { msg, .. } => f.write_str(msg),
            PinFixError::Lookup(e) => write!(f, "{e}"),
            PinFixError::NotAnImage => f.write_str("not a registry image"),
        }
    }
}

impl std::error::Error for PinFixError {}

impl From<GhError> for PinFixError {
    fn from(e: GhError) -> PinFixError {
        PinFixError::Lookup(e)
    }
}

/// `shapeErr`: the fix cannot edit the source the way it is written.
pub fn shape_err(msg: impl Into<String>) -> PinFixError {
    PinFixError::new(NoFixCode::UnsupportedShape, msg)
}

/// `judgmentErr`: the right change needs a decision of a person.
pub fn judgment_err(msg: impl Into<String>) -> PinFixError {
    PinFixError::new(NoFixCode::NeedsJudgment, msg)
}

/// `noFixOf`: the reason shown with the finding for the error of a pin fix.
pub fn no_fix_of(err: &PinFixError) -> NoFix {
    match err {
        PinFixError::Reason { code, msg, .. } => NoFix { code: *code, reason: msg.clone(), option: String::new() },
        // What is left are the failed lookups
        _ => NoFix {
            code: NoFixCode::LookupFailed,
            reason: format!("pinning needs GitHub to resolve the ref and the lookup failed: {err}"),
            option: String::new(),
        },
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn reasons() {
        let n = no_fix_of(&judgment_err("choose"));
        assert_eq!((n.code, n.reason.as_str()), (NoFixCode::NeedsJudgment, "choose"));
        let n = no_fix_of(&shape_err("bad"));
        assert_eq!((n.code, n.reason.as_str()), (NoFixCode::UnsupportedShape, "bad"));
        let n = no_fix_of(&PinFixError::from(GhError::msg("boom")));
        assert_eq!(n.code, NoFixCode::LookupFailed);
        assert_eq!(n.reason, "pinning needs GitHub to resolve the ref and the lookup failed: boom");
        let e = PinFixError::with_err(NoFixCode::OnlineRequired, "offline", GhError::sentinel(Sentinel::ImagesOffline));
        assert!(e.is(Sentinel::ImagesOffline) && !e.is(Sentinel::NotFound));
        assert_eq!(e.to_string(), "offline");
    }
}
