//! The tests of rule_misfeature_test.go.

use std::sync::Arc;

use jactionlint_core::Error;

use super::*;
use crate::pass::Visitor;

fn lint(cfg: &str, src: &str) -> Vec<Error> {
    let cfg = Arc::new(jactionlint_config::parse_config(cfg.as_bytes()).unwrap());
    let (w, errs) = jactionlint_workflow::parse(src);
    assert!(errs.is_empty(), "{errs:?}");
    let mut r = RuleMisfeature::new();
    r.base.set_config(cfg);
    let mut v = Visitor::new();
    v.add_pass(&mut r);
    v.visit(&w.unwrap()).unwrap();
    r.base.take_errs()
}

/// `findingName`.
fn finding_name(e: &Error) -> &str {
    if e.retired_id.is_empty() { &e.id } else { &e.retired_id }
}

#[test]
fn shells() {
    let cfg = "rules:\n  misfeature:\n    level: warn\n    pedantic: true\n";
    for (shell, want) in [
        ("bash", ""),
        ("sh", ""),
        ("pwsh", ""),
        ("powershell", ""),
        ("python", ""),
        ("BASH", ""),
        ("bash -eo pipefail {0}", ""),
        ("cmd", "misfeature"),
        ("CMD", "misfeature"),
        ("cmd.exe /c {0}", "misfeature"),
        ("perl {0}", "misfeature-custom-shell"),
        ("zsh", "misfeature-custom-shell"),
        ("${{ matrix.shell }}", ""),
        // A path to a shell is the shell
        ("/usr/bin/bash {0}", ""),
        ("/bin/sh -e {0}", ""),
        ("bash.exe", ""),
        ("C:\\Windows\\System32\\cmd.exe /c", "misfeature"),
        ("/usr/bin/cmd", "misfeature"),
        ("C:\\Program\\PWSH.EXE", ""),
        ("./custom-shell", "misfeature-custom-shell"),
        ("/opt/tools/zsh {0}", "misfeature-custom-shell"),
    ] {
        let src = format!(
            "on: push\njobs:\n  j:\n    runs-on: ${{{{ matrix.os }}}}\n    strategy:\n      matrix:\n        os: [a]\n        shell: [b]\n    steps:\n      - run: echo\n        shell: '{shell}'\n"
        );
        let got: Vec<String> = lint(cfg, &src).iter().map(|e| finding_name(e).to_string()).collect();
        if want.is_empty() {
            assert!(got.is_empty(), "{shell}: {got:?}");
        } else {
            assert_eq!(got, [want], "{shell}");
        }
    }
}

#[test]
fn custom_shell_needs_pedantic() {
    let src = "on: push\ndefaults:\n  run:\n    shell: zsh\njobs:\n  j:\n    runs-on: ubuntu-latest\n    defaults:\n      run:\n        shell: cmd\n    steps:\n      - run: echo\n";
    let got: Vec<String> = lint("rules:\n  misfeature: warn\n", src).iter().map(|e| e.to_string()).collect();
    assert_eq!(
        got,
        [
            ":10:16: shell \"cmd\" is the Windows cmd shell, which has no formal grammar so scripts cannot be analyzed reliably, and it has not been the default shell of Windows runners since 2019. use \"pwsh\", \"bash\" or another shell instead [misfeature]"
        ]
    );
}

#[test]
fn pip_install() {
    for (uses, want) in [("actions/setup-python@v6", 1), ("Actions/Setup-Python@v6", 1), ("actions/setup-node@v4", 0)] {
        let src = format!(
            "on: push\njobs:\n  j:\n    runs-on: ubuntu-latest\n    steps:\n      - uses: {uses}\n        with:\n          pip-install: x\n"
        );
        assert_eq!(lint("rules:\n  misfeature: warn\n", &src).len(), want, "{uses}");
    }
}
