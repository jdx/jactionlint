//! What a command may touch (policy.go).

use std::fmt;

use jactionlint_core::gofmt::go_quote;
use serde::{Deserialize, Serialize};

/// `Net`: the network access of the command.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default, Serialize)]
#[serde(rename_all = "lowercase")]
pub enum Net {
    /// `NetOpen`: no restriction on the network.
    #[default]
    Open,
    /// `NetNone`: creating internet sockets (AF_INET, AF_INET6) is denied. Unix sockets still work.
    None,
    /// `NetProxy`: TCP connects only to the connect ports (Landlock rules are by port), and UDP and raw sockets are
    /// denied. It needs Landlock ABI 4 (Linux 6.7) or Seatbelt.
    Proxy,
}

impl Net {
    /// The name of the mode, as `--net` takes it.
    pub fn as_str(self) -> &'static str {
        match self {
            Net::Open => "open",
            Net::None => "none",
            Net::Proxy => "proxy",
        }
    }

    /// The mode of a name.
    pub fn parse(s: &str) -> Option<Net> {
        match s {
            "open" => Some(Net::Open),
            "none" => Some(Net::None),
            "proxy" => Some(Net::Proxy),
            _ => None,
        }
    }
}

impl fmt::Display for Net {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(self.as_str())
    }
}

/// `PolicyVersion`: the version of the serialized policy. The helper refuses any other.
pub const POLICY_VERSION: i64 = 1;

/// `Policy`: what a command may touch. Paths must be absolute. A path that does not exist is ignored.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize)]
pub struct Policy {
    pub version: i64,
    /// Read and execute access to the paths (directories apply to everything beneath).
    #[serde(skip_serializing_if = "Vec::is_empty")]
    pub exec: Vec<String>,
    /// Read-only access.
    #[serde(skip_serializing_if = "Vec::is_empty")]
    pub read: Vec<String>,
    /// Read, write, create, delete and execute access.
    #[serde(skip_serializing_if = "Vec::is_empty")]
    pub write: Vec<String>,
    pub net: Net,
    /// The TCP ports that the command may connect to when the network mode is [`Net::Proxy`].
    #[serde(skip_serializing_if = "Vec::is_empty")]
    pub connect_ports: Vec<u16>,
    /// The command.
    pub argv: Vec<String>,
    /// The whole environment of the command, in `KEY=VALUE` form: nothing is inherited.
    #[serde(skip_serializing_if = "Vec::is_empty")]
    pub env: Vec<String>,
    /// The working directory of the command.
    #[serde(skip_serializing_if = "String::is_empty")]
    pub dir: String,
}

/// The serialized policy as it is read, before it is checked.
#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct RawPolicy {
    #[serde(default)]
    version: i64,
    #[serde(default)]
    exec: Option<Vec<String>>,
    #[serde(default)]
    read: Option<Vec<String>>,
    #[serde(default)]
    write: Option<Vec<String>>,
    #[serde(default)]
    net: String,
    #[serde(default)]
    connect_ports: Option<Vec<u16>>,
    #[serde(default)]
    argv: Option<Vec<String>>,
    #[serde(default)]
    env: Option<Vec<String>>,
    #[serde(default)]
    dir: String,
}

/// `filepath.IsAbs` on Unix.
fn is_abs(p: &str) -> bool {
    p.starts_with('/')
}

impl Policy {
    /// `Validate`: checks a policy before it is applied. The helper calls it on what it reads, so it must not trust
    /// it. `net` is the network mode as it was written, which may be unknown.
    fn validate_raw(&self, net: &str) -> Result<(), String> {
        if self.version != POLICY_VERSION {
            return Err(format!("policy version {} is not supported (want {POLICY_VERSION})", self.version));
        }
        if Net::parse(net).is_none() {
            return Err(format!("unknown network mode {}", go_quote(net)));
        }
        if self.argv.first().is_none_or(String::is_empty) {
            return Err("policy has no command".to_string());
        }
        for list in [&self.exec, &self.read, &self.write] {
            for s in list {
                if !is_abs(s) {
                    return Err(format!("policy path {} is not absolute", go_quote(s)));
                }
                if s.contains('\0') {
                    return Err("policy path contains a NUL byte".to_string());
                }
            }
        }
        if !self.dir.is_empty() && !is_abs(&self.dir) {
            return Err(format!("policy directory {} is not absolute", go_quote(&self.dir)));
        }
        if self.net != Net::Proxy && !self.connect_ports.is_empty() {
            return Err("connect ports only apply to the proxy network mode".to_string());
        }
        Ok(())
    }

    /// `Validate`: checks a policy before it is applied.
    pub fn validate(&self) -> Result<(), String> {
        self.validate_raw(self.net.as_str())
    }

    /// `Marshal`: the policy serialized, with the current version when it has none.
    pub fn marshal(&mut self) -> Vec<u8> {
        if self.version == 0 {
            self.version = POLICY_VERSION;
        }
        serde_json::to_vec(self).unwrap_or_default()
    }
}

/// `ParsePolicy`: decodes and checks a serialized policy. Unknown fields and data after the policy are errors.
pub fn parse_policy(b: &[u8]) -> Result<Policy, String> {
    // serde reads a struct from an array too; encoding/json does not
    if b.iter().find(|c| !c.is_ascii_whitespace()) == Some(&b'[') {
        return Err("invalid policy: json: cannot unmarshal array into Go value of type sandbox.Policy".to_string());
    }
    let mut it = serde_json::Deserializer::from_slice(b).into_iter::<Option<RawPolicy>>();
    let raw = match it.next() {
        Some(Ok(raw)) => raw,
        Some(Err(e)) => return Err(format!("invalid policy: {e}")),
        None => return Err("invalid policy: EOF".to_string()),
    };
    // json.Decoder.More: a value follows unless the next byte that is not white space is ']' or '}'
    let rest = &b[it.byte_offset()..];
    if rest.iter().find(|c| !c.is_ascii_whitespace()).is_some_and(|c| *c != b']' && *c != b'}') {
        return Err("invalid policy: trailing data".to_string());
    }
    // `null` decodes to the zero policy, which the check refuses
    let raw = raw.unwrap_or(RawPolicy {
        version: 0,
        exec: None,
        read: None,
        write: None,
        net: String::new(),
        connect_ports: None,
        argv: None,
        env: None,
        dir: String::new(),
    });
    let p = Policy {
        version: raw.version,
        exec: raw.exec.unwrap_or_default(),
        read: raw.read.unwrap_or_default(),
        write: raw.write.unwrap_or_default(),
        net: Net::parse(&raw.net).unwrap_or_default(),
        connect_ports: raw.connect_ports.unwrap_or_default(),
        argv: raw.argv.unwrap_or_default(),
        env: raw.env.unwrap_or_default(),
        dir: raw.dir,
    };
    p.validate_raw(&raw.net)?;
    Ok(p)
}
