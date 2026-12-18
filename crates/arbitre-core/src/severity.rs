//! The port of severity.go: how serious a finding is.

use std::fmt;

/// How serious a finding is. [`Severity::Off`] means that a rule is turned off; it never reaches a finding.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub enum Severity {
    #[default]
    Off,
    Info,
    Warn,
    Error,
}

impl Severity {
    /// The name in configuration files and on the command line.
    pub fn as_str(self) -> &'static str {
        match self {
            Severity::Off => "off",
            Severity::Info => "info",
            Severity::Warn => "warn",
            Severity::Error => "error",
        }
    }

    /// `ParseSeverity`: "off", "info", "warn" (or "warning") and "error", in any case and with blanks around them.
    pub fn parse(s: &str) -> Option<Severity> {
        match s.trim().to_lowercase().as_str() {
            "off" => Some(Severity::Off),
            "info" => Some(Severity::Info),
            "warn" | "warning" => Some(Severity::Warn),
            "error" => Some(Severity::Error),
            _ => None,
        }
    }
}

impl fmt::Display for Severity {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(self.as_str())
    }
}

#[cfg(test)]
mod tests {
    use super::Severity;

    #[test]
    fn parse_like_v2() {
        assert_eq!(Severity::parse(" Warning "), Some(Severity::Warn));
        assert_eq!(Severity::parse("ERROR"), Some(Severity::Error));
        assert_eq!(Severity::parse("fatal"), None);
        assert!(Severity::Error > Severity::Warn && Severity::Info > Severity::Off);
    }
}
