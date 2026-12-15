//! The port of rule_insecure_ssh_keyscan.go: `ssh-keyscan` output that a `run:` script writes to a known_hosts file.

use jactionlint_core::gofmt::{go_quote, go_to_lower};
use jactionlint_shell::runscript::Script;
use jactionlint_workflow::ast::{Exec, Job, Step, Workflow};

use super::download_util::ShellScope;
use crate::pass::{Pass, VisitResult};
use crate::rule::{ActionScope, Rule, RuleBase, RuleFactory};
use crate::support::helpers::rule_enabled;

/// `RuleInsecureSSHKeyscan`: the scan trusts whatever key the server presents when the job runs (trust on first
/// use). A script that prints the fingerprints of the scanned keys with `ssh-keygen -l` is assumed to compare them,
/// and is not reported.
pub struct RuleInsecureSshKeyscan {
    base: RuleBase,
    shell: ShellScope,
}

impl RuleInsecureSshKeyscan {
    pub fn new() -> RuleInsecureSshKeyscan {
        RuleInsecureSshKeyscan {
            base: RuleBase::new(
                "insecure-ssh-keyscan",
                "Checks that SSH host keys are not collected with ssh-keyscan without being verified",
            ),
            shell: ShellScope::default(),
        }
    }
}

impl Default for RuleInsecureSshKeyscan {
    fn default() -> RuleInsecureSshKeyscan {
        RuleInsecureSshKeyscan::new()
    }
}

/// `knownHostsWriteOf`: the known_hosts file the output of the ssh-keyscan command `k` is written to, if any.
fn known_hosts_write_of(sc: &Script, k: usize) -> Option<&str> {
    let kc = &sc.commands[k];
    for r in &sc.redirects {
        let Some(t) = &r.target else { continue };
        if !r.write || !go_to_lower(&t.value).contains("known_hosts") {
            continue;
        }
        let ours = match r.cmd {
            Some(c) if c == k => true,
            Some(c) if kc.pipeline.is_some() && sc.commands[c].pipeline == kc.pipeline => true,
            // wordHasCommand
            Some(c) if sc.commands[c].words.iter().any(|w| w.subs.contains(&k)) => true,
            _ => r.group && r.inner.contains(&k),
        };
        if !ours || r.fd == "2" {
            continue;
        }
        return Some(&t.value);
    }
    None
}

impl Pass for RuleInsecureSshKeyscan {
    fn visit_workflow_pre(&mut self, n: &Workflow) -> VisitResult {
        self.shell.enter_workflow(n);
        Ok(())
    }

    fn visit_job_pre(&mut self, n: &Job) -> VisitResult {
        self.shell.enter_job(n);
        Ok(())
    }

    fn visit_job_post(&mut self, _n: &Job) -> VisitResult {
        self.shell.leave_job();
        Ok(())
    }

    fn visit_step(&mut self, n: &Step) -> VisitResult {
        let Some(Exec::Run(run)) = &n.exec else { return Ok(()) };
        let Some(a) = self.shell.analyze(run) else { return Ok(()) };
        let sc = &a.script;
        if sc.commands.iter().any(|c| c.name == "ssh-keygen" && c.has_flag(&["-l"])) {
            return Ok(()); // the fingerprints are shown to be compared
        }
        for (i, k) in sc.commands.iter().enumerate() {
            if k.name != "ssh-keyscan" {
                continue;
            }
            let Some(target) = known_hosts_write_of(sc, i) else { continue };
            self.base.report_id(
                "insecure-ssh-keyscan",
                a.pos(k.loc.offset),
                format!(
                    "\"ssh-keyscan\" writes the host key it receives to {}, so the key of whoever answers the connection is trusted (trust on first use), and an attacker on the path to the server can take it over for every later ssh, scp or rsync. store the verified host key in a secret or variable and write that to the known_hosts file instead",
                    go_quote(target)
                ),
            );
        }
        Ok(())
    }
}

impl Rule for RuleInsecureSshKeyscan {
    fn base(&self) -> &RuleBase {
        &self.base
    }
    fn base_mut(&mut self) -> &mut RuleBase {
        &mut self.base
    }
}

/// The factory of the rule, which `rule::PORTED` lists.
pub static FACTORY: RuleFactory = RuleFactory {
    name: "insecure-ssh-keyscan",
    ids: &["insecure-ssh-keyscan"],
    action: ActionScope::Applies,
    action_except: &[],
    new: |env| {
        if !rule_enabled(env.config.as_deref(), "insecure-ssh-keyscan") {
            return vec![];
        }
        vec![Box::new(RuleInsecureSshKeyscan::new())]
    },
};

#[cfg(test)]
mod tests {
    use super::super::download_util::testing::{DEFAULT_PROFILE, download_workflow, lines, lint};
    use super::*;

    #[test]
    fn keyscan() {
        let tests: &[(&str, &str, &[usize])] = &[
            ("append", "ssh-keyscan example.com >> ~/.ssh/known_hosts", &[7]),
            ("overwrite", "ssh-keyscan -t ed25519 example.com > $HOME/.ssh/known_hosts", &[7]),
            ("tee", "ssh-keyscan -H example.com | tee -a ~/.ssh/known_hosts", &[7]),
            ("sudo tee", "ssh-keyscan example.com | sudo tee -a /etc/ssh/ssh_known_hosts >/dev/null", &[7]),
            ("through a filter", "ssh-keyscan example.com 2>/dev/null | sort -u >> ~/.ssh/known_hosts", &[7]),
            ("command substitution", "echo \"$(ssh-keyscan example.com)\" >> ~/.ssh/known_hosts", &[7]),
            ("group", "{ ssh-keyscan a.example.com; ssh-keyscan b.example.com; } >> ~/.ssh/known_hosts", &[7, 7]),
            ("secret host", "ssh-keyscan ${{ secrets.DEPLOY_HOST }} >> ~/.ssh/known_hosts", &[7]),
            ("after mkdir", "mkdir -p ~/.ssh\nssh-keyscan example.com >> ~/.ssh/known_hosts", &[8]),
            (
                "fingerprints are compared",
                "ssh-keyscan example.com > keys\nssh-keygen -lf keys\ncat keys >> ~/.ssh/known_hosts",
                &[],
            ),
            ("printed only", "ssh-keyscan example.com", &[]),
            ("another file", "ssh-keyscan example.com > keys.txt", &[]),
            ("stderr", "ssh-keyscan example.com 2>> ~/.ssh/known_hosts", &[]),
            ("verified key", "echo \"${{ secrets.KNOWN_HOSTS }}\" >> ~/.ssh/known_hosts", &[]),
        ];
        for (what, script, want) in tests {
            let errs = lint(&FACTORY, &download_workflow(script), Some(DEFAULT_PROFILE));
            assert_eq!(lines(&errs, "insecure-ssh-keyscan"), *want, "{what}");
        }
    }
}
