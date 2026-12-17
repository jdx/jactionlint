//! The Seatbelt (SBPL) profile of a policy, for sandbox-exec on macOS (seatbelt.go). It is built on every OS so that
//! its text can be tested everywhere; only the macOS backend runs it.

use std::collections::BTreeSet;

use super::{Net, Policy, clean_paths};

/// `seatbeltProfile`: the policy as a profile.
///
/// The profile starts from "allow default" and closes what a step must not touch; the last rule that matches wins. A
/// profile that starts from "deny default" has to list every Mach service, sysctl and system file that a dynamically
/// linked program needs, and a missing one makes bash abort at start. The price of this shape is that a place that the
/// profile does not name is readable (like /etc on Linux), so the places that hold personal data are named: the users'
/// home directories, external volumes and the keychains. Writing is allowed nowhere except the allow list.
pub(crate) fn seatbelt_profile(p: &Policy) -> String {
    let q = |s: &str| format!("\"{}\"", s.replace('\\', "\\\\").replace('"', "\\\""));
    let mut b = String::new();
    let mut w = |line: &str| {
        b.push_str(line);
        b.push('\n');
    };
    let subpaths = |paths: &[String]| {
        let mut paths = clean_paths(paths);
        paths.sort();
        paths.iter().map(|s| format!("(subpath {})", q(s))).collect::<Vec<_>>().join(" ")
    };
    // macOS keeps /tmp, /var and /etc under /private. clean_paths resolves links, and /private/... is what the kernel
    // matches; the names a step uses are links to them.
    let allowed: Vec<String> = p.exec.iter().chain(&p.read).chain(&p.write).cloned().collect();

    w("(version 1)");
    w(";; everything is allowed first; the rules below close what a step must not touch (the last matching rule wins)");
    w("(allow default)");

    w(";; files: nothing is written except the allow list");
    w("(deny file-write*)");
    if !p.write.is_empty() {
        w(&format!("(allow file-write* {})", subpaths(&p.write)));
        // A subpath holds the directory itself too, so the step could remove or rename RUNNER_TEMP or the workspace and
        // put a link in its place, which the runner and the next step's grant would then follow. Landlock grants only
        // what is beneath a directory; this keeps the same shape. The ancestors' file-write-create below stays: the
        // root cannot go away, so creating it only answers "exists".
        let mut roots = clean_paths(&p.write);
        roots.sort();
        let literals = roots.iter().map(|s| format!("(literal {})", q(s))).collect::<Vec<_>>().join(" ");
        w(&format!("(deny file-write-unlink {literals})"));
    }
    w(
        "(allow file-write* (literal \"/dev/null\") (literal \"/dev/dtracehelper\") (literal \"/dev/tty\") (regex #\"^/dev/ttys[0-9]+$\"))",
    );

    // mkdir -p tries to create every directory of a path and expects "exists" for the ones that are there; a denied
    // parent would answer "not permitted" and the tool would stop. Creating the ancestors themselves is allowed (they
    // exist, so nothing is created), their other children stay closed.
    let mut seen = BTreeSet::new();
    for wp in clean_paths(&p.write) {
        let mut d = wp;
        while d != "/" && d != "." && !seen.contains(&d) {
            seen.insert(d.clone());
            w(&format!("(allow file-write-create (literal {}))", q(&d)));
            d = parent_dir(&d);
        }
    }

    w(";; files: the places with personal data are closed, then what the step may read is opened again");
    // Only the contents are closed (file-read-data, which also covers listing a directory). A stat still works, as with
    // Landlock: node's realpath and mkdir -p stat every parent directory and stop on "not permitted".
    w(
        "(deny file-read-data (subpath \"/Users\") (subpath \"/Volumes\") (subpath \"/private/var/root\") (subpath \"/Library/Keychains\"))",
    );
    if !allowed.is_empty() {
        w(&format!("(allow file-read-data {})", subpaths(&allowed)));
    }

    w(";; unix sockets: no agent or daemon socket outside the allow list (ssh-agent, docker.sock)");
    w(
        "(deny network-outbound (remote unix-socket (subpath \"/private/tmp\") (subpath \"/private/var\") (subpath \"/Users\") (subpath \"/Volumes\")))",
    );
    if !p.write.is_empty() {
        w(&format!("(allow network-outbound (remote unix-socket {}))", subpaths(&p.write)));
    }

    match p.net {
        Net::None => {
            w(";; network: none (unix sockets stay)");
            w("(deny network-outbound (remote ip))");
            w("(deny network-inbound (local ip))");
        }
        Net::Proxy => {
            w(";; network: only the ports of the proxy and the cache service on this machine");
            w("(deny network-outbound (remote ip))");
            for port in &p.connect_ports {
                w(&format!("(allow network-outbound (remote ip {}))", q(&format!("localhost:{port}"))));
            }
        }
        Net::Open => w(";; network: open"),
    }
    b
}

/// `parentDir`.
fn parent_dir(p: &str) -> String {
    match p.rfind('/') {
        Some(i) if i > 0 => p[..i].to_string(),
        _ => "/".to_string(),
    }
}
