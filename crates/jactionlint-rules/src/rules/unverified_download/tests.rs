use super::super::download_util::testing::{DEFAULT_PROFILE, download_workflow, lines, lint};
use super::*;

fn check(src: &str, cfg: Option<&str>, want: &[usize], what: &str) {
    let errs = lint(&FACTORY, src, cfg);
    assert_eq!(lines(&errs, "unverified-download"), want, "{what}");
}

#[test]
fn downloads() {
    let tests: &[(&str, &str, &[usize])] = &[
        ("curl to sh", "curl -fsSL https://example.com/install.sh | sh", &[7]),
        ("curl to sudo bash", "curl -fsSL https://example.com/install.sh | sudo bash -s -- -y", &[7]),
        ("wget to bash", "wget -qO- https://example.com/install.sh | bash", &[7]),
        ("process substitution", "bash <(curl -fsSL https://example.com/install.sh)", &[7]),
        ("command substitution", "sh -c \"$(curl -fsSL https://example.com/install.sh)\"", &[7]),
        ("eval", "eval \"$(curl -fsSL https://example.com/env.sh)\"", &[7]),
        ("source", "source <(curl -fsSL https://example.com/env.sh)", &[7]),
        ("python", "curl -sSL https://install.example.com | python3 -", &[7]),
        ("python with args", "curl -sSL https://install.example.com | python3 - install", &[7]),
        ("node with args", "curl -sSL https://install.example.com | node - arg", &[7]),
        ("ruby with args", "curl -sSL https://install.example.com | ruby - x", &[7]),
        ("perl with args", "curl -sSL https://install.example.com | perl - x", &[7]),
        ("php with args", "curl -sSL https://install.example.com | php - x", &[7]),
        ("python script file with args", "curl -sSL https://install.example.com | python3 script.py x", &[]),
        ("dynamic url", "curl -fsSL \"$INSTALL_URL\" | sh", &[7]),
        ("second line", "echo hi\ncurl -fsSL https://example.com/install.sh | sh", &[8]),
        ("two downloads", "curl https://a.example.com/i | sh\nwget -O- https://b.example.com/i | sh", &[7, 8]),
        ("tar is not an interpreter", "curl -fsSL https://example.com/x.tar.gz | tar xz", &[]),
        ("jq", "curl -fsSL https://example.com/x.json | jq .", &[]),
        (
            "python code",
            "curl -fsSL https://example.com/x.json | python3 -c 'import sys; print(sys.stdin.read())'",
            &[],
        ),
        ("python module", "curl -fsSL https://example.com/x.json | python3 -m json.tool", &[]),
        ("shell reading a file", "curl -fsSL https://example.com/x | bash script.sh", &[]),
        ("shell running a command", "curl -fsSL https://example.com/x | sh -c 'cat'", &[]),
        (
            "commit pinned",
            "curl -fsSL https://raw.githubusercontent.com/o/r/0123456789abcdef0123456789abcdef01234567/install.sh | sh",
            &[],
        ),
        ("branch is not pinned", "curl -fsSL https://raw.githubusercontent.com/o/r/main/install.sh | sh", &[7]),
        ("short sha is not pinned", "curl -fsSL https://raw.githubusercontent.com/o/r/0123456/install.sh | sh", &[7]),
        ("localhost", "curl -fsSL http://localhost:8080/install.sh | sh", &[]),
        ("private address", "curl -fsSL http://10.0.0.5/install.sh | sh", &[]),
        ("archive downloaded to a file", "curl -fsSL https://example.com/x -o x.tgz\ntar xzf x.tgz", &[]),
        ("chmod and run", "curl -fsSLo tool https://example.com/tool\nchmod +x tool\n./tool --version", &[7]),
        ("chmod only", "curl -fsSLo tool https://example.com/tool\nchmod 755 tool", &[7]),
        ("wget default name", "wget https://example.com/dl/tool.sh\nbash tool.sh", &[7]),
        ("remote name", "curl -fsSLO https://example.com/dl/tool\nchmod u+x ./tool", &[7]),
        ("redirect", "curl -fsSL https://example.com/tool > tool\nchmod a+x tool", &[7]),
        (
            "tee",
            "curl -fsSL https://example.com/tool | sudo tee /usr/local/bin/tool >/dev/null\nsudo chmod 0755 /usr/local/bin/tool",
            &[7],
        ),
        (
            "moved before chmod",
            "curl -fsSLo tool https://example.com/tool\nsudo mv tool /usr/local/bin/tool\nsudo chmod +x /usr/local/bin/tool",
            &[7],
        ),
        (
            "moved into a directory",
            "curl -fsSLo tool https://example.com/tool\nsudo mv tool /usr/local/bin/\nsudo chmod +x /usr/local/bin/tool",
            &[7],
        ),
        (
            "moved into a directory without a slash",
            "curl -fsSLo tool https://example.com/tool\nsudo mv tool /usr/local/bin\nsudo chmod +x /usr/local/bin/tool",
            &[7],
        ),
        (
            "copied into a directory without a slash",
            "curl -fsSLo tool https://example.com/tool\ncp tool bin\nchmod +x bin/tool",
            &[7],
        ),
        ("install -m", "curl -fsSLo tool https://example.com/tool\nsudo install -m 755 tool /usr/local/bin/tool", &[7]),
        ("dpkg", "curl -fsSLo x.deb https://example.com/x.deb\nsudo dpkg -i x.deb", &[7]),
        ("apt install of a file", "curl -fsSLo x.deb https://example.com/x.deb\nsudo apt-get install -y ./x.deb", &[7]),
        ("wget output document", "wget -O /tmp/tool https://example.com/tool\nchmod +x /tmp/tool\n/tmp/tool", &[7]),
        ("source a file", "curl -fsSLo env.sh https://example.com/env.sh\nsource ./env.sh", &[7]),
        ("reported once", "curl -fsSLo tool https://example.com/tool\nchmod +x tool\n./tool\n./tool", &[7]),
        (
            "checksum",
            "curl -fsSLo tool https://example.com/tool\necho \"abc  tool\" | sha256sum -c -\nchmod +x tool\n./tool",
            &[],
        ),
        ("shasum", "curl -fsSLo tool https://example.com/tool\nshasum -a 256 -c tool.sha256\nchmod +x tool", &[]),
        ("gpg", "curl -fsSLo tool https://example.com/tool\ngpg --verify tool.asc tool\nchmod +x tool", &[]),
        (
            "cosign",
            "curl -fsSLo tool https://example.com/tool\ncosign verify-blob --signature s tool\nchmod +x tool",
            &[],
        ),
        (
            "attestation",
            "curl -fsSLo tool https://example.com/tool\ngh attestation verify tool --repo o/r\nchmod +x tool",
            &[],
        ),
        (
            "check after the run",
            "curl -fsSLo tool https://example.com/tool\nchmod +x tool\n./tool\nsha256sum -c sums",
            &[7],
        ),
        ("archive is not executed", "curl -fsSLo x.tgz https://example.com/x.tgz\ntar xzf x.tgz", &[]),
        ("another file", "curl -fsSLo data.json https://example.com/data.json\nchmod +x build.sh", &[]),
        (
            "gpg import is not a verification",
            "curl -fsSLo tool https://example.com/tool\ngpg --import key.asc\nchmod +x tool",
            &[7],
        ),
        ("stdout is not a file", "curl -fsSL https://example.com/tool -o -\nchmod +x -", &[]),
        (
            "printing the hash is not a check",
            "curl -fsSLo tool https://example.com/tool\nsha256sum tool\nchmod +x tool",
            &[7],
        ),
        ("shasum without -c", "curl -fsSLo tool https://example.com/tool\nshasum -a 256 tool\nchmod +x tool", &[7]),
        (
            "openssl dgst prints the hash",
            "curl -fsSLo tool https://example.com/tool\nopenssl dgst -sha256 tool\nchmod +x tool",
            &[7],
        ),
        (
            "openssl dgst -verify",
            "curl -fsSLo tool https://example.com/tool\nopenssl dgst -sha256 -verify key.pem -signature tool.sig tool\nchmod +x tool",
            &[],
        ),
        ("sha256sum --check", "curl -fsSLo tool https://example.com/tool\nsha256sum --check sums\nchmod +x tool", &[]),
        ("install -t", "curl -fsSLo tool https://example.com/tool\nsudo install -m 755 -t /usr/local/bin tool", &[7]),
        (
            "install --target-directory",
            "curl -fsSLo tool https://example.com/tool\nsudo install -m755 --target-directory=/usr/local/bin tool",
            &[7],
        ),
        (
            "install -Dm755",
            "curl -fsSLo tool https://example.com/tool\nsudo install -Dm755 tool /usr/local/bin/tool",
            &[7],
        ),
        (
            "install -Dm 755",
            "curl -fsSLo tool https://example.com/tool\nsudo install -Dm 755 tool /usr/local/bin/tool",
            &[7],
        ),
        (
            "install without a mode",
            "curl -fsSLo tool https://example.com/tool\nsudo install -t /usr/local/share tool",
            &[],
        ),
        ("python script", "curl -fsSLo install.py https://example.com/install.py\npython3 install.py", &[7]),
        ("node script", "curl -fsSLo install.js https://example.com/install.js\nnode install.js", &[7]),
        (
            "pathed interpreter",
            "curl -fsSLo install.py https://example.com/install.py\n/usr/bin/python3 install.py",
            &[7],
        ),
        (
            "env interpreter",
            "curl -fsSLo install.py https://example.com/install.py\n/usr/bin/env python3 install.py",
            &[7],
        ),
        (
            "node -r runs the script",
            "curl -fsSLo app.js https://example.com/app.js\nnode -r dotenv/config app.js",
            &[7],
        ),
        ("ruby -r runs the script", "curl -fsSLo app.rb https://example.com/app.rb\nruby -r json app.rb", &[7]),
        ("node --check only parses", "curl -fsSLo app.js https://example.com/app.js\nnode --check app.js", &[]),
        ("ruby -c only parses", "curl -fsSLo app.rb https://example.com/app.rb\nruby -c app.rb", &[]),
        (
            "python -Werror is no -r",
            "curl -fsSLo data.json https://example.com/data.json\npython3 -Werror run.py data.json",
            &[],
        ),
        ("php -r is code", "curl -fsSLo data.php https://example.com/data.php\nphp -r 'echo 1;' data.php", &[]),
        ("perl script", "wget https://example.com/install.pl\nperl install.pl", &[7]),
        (
            "python -c does not run the file",
            "curl -fsSLo data.json https://example.com/data.json\npython3 -c 'print(1)' data.json",
            &[],
        ),
        ("curl -k", "curl -k https://example.com/x -o x", &[7]),
        ("curl cluster -k", "curl -fsSLk https://example.com/x -o x", &[7]),
        ("curl --insecure", "curl --insecure https://example.com/x -o x", &[7]),
        ("wget no check", "wget --no-check-certificate https://example.com/x", &[7]),
        ("curl -K is a config file", "curl -K cfg https://example.com/x -o x", &[]),
    ];
    for (what, script, want) in tests {
        check(&download_workflow(script), Some(DEFAULT_PROFILE), want, what);
    }
}

#[test]
fn allow() {
    let cfg = "profile: default\nrules:\n  unverified-download:\n    allow: [mise.run, \"https://get.example.com/\"]\n";
    let tests: &[(&str, &[usize])] = &[
        ("curl https://mise.run | sh", &[]),
        ("curl https://get.example.com/install | sh", &[]),
        ("curl https://get.example.com.evil.net/install | sh", &[7]),
        ("curl https://other.example.com/install | sh", &[7]),
    ];
    for (script, want) in tests {
        check(&download_workflow(script), Some(cfg), want, script);
    }
}

#[test]
fn shells() {
    const SCRIPT: &str = "curl -fsSL https://example.com/i.sh | sh";
    let wf = |job: &str| format!("on: push\n{job}");
    let tests: Vec<(&str, String, &[usize])> = vec![
        (
            "default shell",
            wf(&format!("jobs:\n  a:\n    runs-on: ubuntu-latest\n    steps:\n      - run: {SCRIPT}\n")),
            &[6],
        ),
        (
            "windows default shell is pwsh",
            wf(&format!("jobs:\n  a:\n    runs-on: windows-latest\n    steps:\n      - run: {SCRIPT}\n")),
            &[],
        ),
        (
            "windows with bash",
            wf(&format!(
                "jobs:\n  a:\n    runs-on: windows-latest\n    steps:\n      - run: {SCRIPT}\n        shell: bash\n"
            )),
            &[6],
        ),
        (
            "job default bash on windows",
            wf(&format!(
                "jobs:\n  a:\n    runs-on: windows-latest\n    defaults:\n      run:\n        shell: bash\n    steps:\n      - run: {SCRIPT}\n"
            )),
            &[9],
        ),
        (
            "workflow default pwsh",
            format!(
                "on: push\ndefaults:\n  run:\n    shell: pwsh\njobs:\n  a:\n    runs-on: ubuntu-latest\n    steps:\n      - run: {SCRIPT}\n"
            ),
            &[],
        ),
        (
            "python shell",
            wf(&format!(
                "jobs:\n  a:\n    runs-on: ubuntu-latest\n    steps:\n      - run: {SCRIPT}\n        shell: python\n"
            )),
            &[],
        ),
        (
            "shell with options",
            wf(&format!(
                "jobs:\n  a:\n    runs-on: ubuntu-latest\n    steps:\n      - run: {SCRIPT}\n        shell: bash --noprofile --norc -eo pipefail {{0}}\n"
            )),
            &[6],
        ),
        (
            "plain scalar position",
            wf(&format!(
                "jobs:\n  a:\n    runs-on: ubuntu-latest\n    steps:\n      - name: x\n        run: echo a && {SCRIPT}\n"
            )),
            &[7],
        ),
        (
            "quoted",
            wf(&format!("jobs:\n  a:\n    runs-on: ubuntu-latest\n    steps:\n      - run: \"{SCRIPT}\"\n")),
            &[6],
        ),
        ("crlf", download_workflow(SCRIPT).replace('\n', "\r\n"), &[7]),
        (
            "expression in the script",
            download_workflow("curl -fsSL https://example.com/${{ matrix.v }}/i.sh | sh"),
            &[7],
        ),
        (
            "two steps",
            wf(&format!(
                "jobs:\n  a:\n    runs-on: ubuntu-latest\n    steps:\n      - run: {SCRIPT}\n      - run: echo\n"
            )),
            &[6],
        ),
    ];
    for (what, src, want) in &tests {
        check(src, Some(DEFAULT_PROFILE), want, what);
    }
}

#[test]
fn off() {
    let errs =
        lint(&FACTORY, &download_workflow("curl https://e.com/i | sh"), Some("rules:\n  unverified-download: off\n"));
    assert!(errs.is_empty());
}

#[test]
fn exec_mode() {
    for (m, want) in [
        ("+x", true),
        ("a+x", true),
        ("u+x", true),
        ("755", true),
        ("0755", true),
        ("700", true),
        ("644", false),
        ("600", false),
        ("775", true),
        ("u=rwx", true),
        ("+rx", true),
        ("u+rw", false),
        ("a-x", false),
        ("", false),
        ("rwx", false),
        ("0644", false),
        ("111", true),
        ("u+s", false),
    ] {
        assert_eq!(has_exec_mode(m), want, "{m:?}");
    }
}

#[test]
fn clustered_insecure_flag_is_named_alone() {
    let errs = lint(&FACTORY, &download_workflow("curl -fsSLk https://example.com/x -o x"), Some(DEFAULT_PROFILE));
    let msg = &errs.iter().rfind(|e| e.id == "unverified-download").unwrap().message;
    assert!(
        msg.starts_with("\"-k\" disables") && msg.contains("remove \"-k\" and"),
        "the message must name -k alone: {msg:?}"
    );
}

#[test]
fn url_bases() {
    assert_eq!(url_base("https://example.com/dl/tool.sh?x=1"), "tool.sh");
    assert_eq!(url_base("https://example.com"), "");
    assert_eq!(url_base("https://example.com/"), "");
    assert_eq!(url_base("dir/file"), "file");
}
