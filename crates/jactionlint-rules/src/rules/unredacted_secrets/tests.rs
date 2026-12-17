//! The tests of rule_unredacted_secrets_test.go and rule_unredacted_secrets_shell_test.go.

use super::*;
use crate::rules::taint::tests::{count, lint};

/// `TestUnredactedSecrets`.
#[test]
fn unredacted_secrets() {
    let step = |env: &str| {
        format!("on: push\njobs:\n  a:\n    runs-on: ubuntu-latest\n    steps:\n      - run: echo\n        env:\n{env}")
    };
    let config = "rules:\n  unredacted-secrets: error\n";
    let tests: &[(&str, usize)] = &[
        ("fromJSON(secrets.A).b", 1),
        ("fromJSON(secrets.A)['b']", 1),
        ("fromJSON(secrets['A']).b.c", 1),
        ("fromJSON(secrets.A).*", 1),
        ("fromJson(secrets.A || secrets.B).b", 1),
        ("fromJSON(secrets.A)", 1),
        ("toJSON(fromJSON(secrets.A))", 1),
        ("fromJSON(fromJSON(secrets.A).b)", 1),
        ("fromJSON(github.event.inputs.a).b", 0),
        ("fromJSON('{\"a\": 1}').a", 0),
        ("secrets.A", 0),
    ];
    for (expr, want) in tests {
        let src = step(&format!("          X: ${{{{ {expr} }}}}\n"));
        assert_eq!(count(&lint(&[&FACTORY], &src, config), "unredacted-secrets"), *want, "{expr}");
    }
}

/// `TestUnredactedSecretsShellTable`: the regression table of the shell model of unredacted-secrets: a snippet of a
/// `run:` script, with the secret CREDS (the env of the workflow) and, for the snippets that say so, K cut from it,
/// and how many findings it gets.
#[test]
fn unredacted_secrets_shell_table() {
    const K: &str = "K=$(jq -r .k <<<\"$CREDS\")\n";
    let tests: &[(&str, bool, &str, usize)] = &[
        ("echo", true, "echo \"$K\"", 1),
        ("printf", true, "printf '%s\\n' \"$K\"", 1),
        ("cat of a here-string", true, "cat <<<\"$K\"", 1),
        ("echo to stderr", true, "echo \"$K\" >&2", 1),
        ("echo inside a text", true, "echo \"prefix $K suffix\"", 1),
        ("echo of a substitution", true, "echo \"$(echo \"$K\")\"", 1),
        ("echo of a cut substitution", false, "echo \"$(jq -r .k <<<\"$CREDS\")\"", 1),
        ("through a pipe to cat", true, "echo \"$K\" | cat", 1),
        ("a copy", true, "K2=\"$K\"\necho \"$K2\"", 1),
        ("an appended value", true, "K+=x\necho \"$K\"", 1),
        ("printf -v and then echo", true, "printf -v OUT '%s' \"$K\"\necho \"$OUT\"", 1),
        ("a heredoc", true, "cat <<EOF\n$K\nEOF", 1),
        ("a cut of the value in a heredoc", true, "cat <<EOF\n${K:0:3}\nEOF", 1),
        ("a heredoc with the value as the default", true, "cat <<EOF\n${MSG:-$K}\nEOF", 1),
        ("a heredoc with the value as the alternate", true, "cat <<EOF\n${MSG:+$K}\nEOF", 1),
        ("a heredoc with the value as a braced default", true, "cat <<EOF\n${MSG:-${K}}\nEOF", 1),
        ("printf with -v as data", true, "printf \"%s %s %s\\n\" -v OUT \"$K\"", 1),
        ("a parameter cut of the secret", false, "P=${CREDS#a}\necho \"$P\"", 1),
        ("a substring from the start", false, "P=${CREDS::8}\necho \"$P\"", 1),
        ("base64 -d of a pipe", false, "B=$(echo \"$CREDS\" | base64 -d)\necho \"$B\"", 1),
        ("base64 -d of a here-string", false, "B=$(base64 -d <<<\"$CREDS\")\necho \"$B\"", 1),
        ("set -x", false, "set -x\nK=$(jq -r .k <<<\"$CREDS\")\n", 1),
        ("set -x and a substitution in an argument", false, "set -x\n./deploy \"$(jq -r .k <<<\"$CREDS\")\"", 1),
        ("mask with echo", true, "echo \"::add-mask::$K\"\necho \"$K\"", 0),
        ("mask with printf", true, "printf '::add-mask::%s\\n' \"$K\"\necho \"$K\"", 0),
        ("mask of a value from a substitution", false, "echo \"::add-mask::$(jq -r .k <<<\"$CREDS\")\"", 0),
        ("mask with more text", true, "echo \"::add-mask::$K extra\"\necho \"$K\"", 1),
        ("mask of a cut", true, "echo \"::add-mask::${K:0:4}\"\necho \"$K\"", 1),
        ("mask redirected to a file", true, "echo \"::add-mask::$K\" > mask.txt\necho \"$K\"", 1),
        ("mask piped on", true, "echo \"::add-mask::$K\" | wc -c\necho \"$K\"", 1),
        ("mask with two arguments", true, "echo \"::add-mask::$K\" \"$K\"\necho \"$K\"", 1),
        ("mask in a branch that may not run", true, "if false; then echo \"::add-mask::$K\"; fi\necho \"$K\"", 1),
        ("mask after &&", true, "[ -n \"$X\" ] && echo \"::add-mask::$K\"\necho \"$K\"", 1),
        ("mask in a loop", true, "for i in $L; do echo \"::add-mask::$K\"; done\necho \"$K\"", 1),
        ("mask and print in one branch", true, "if [ -n \"$K\" ]; then\necho \"::add-mask::$K\"\necho \"$K\"\nfi", 0),
        (
            "mask in an inner branch and print in the outer one",
            true,
            "if [ -n \"$K\" ]; then\nif [ -n \"$X\" ]; then echo \"::add-mask::$K\"; fi\necho \"$K\"\nfi",
            1,
        ),
        (
            "mask in an outer branch and print in an inner one",
            true,
            "if a; then\necho \"::add-mask::$K\"\nif b; then echo \"$K\"; fi\nfi",
            0,
        ),
        (
            "mask in one branch and print in the other",
            true,
            "if a; then echo \"::add-mask::$K\"; else echo \"$K\"; fi",
            1,
        ),
        ("mask in a group", true, "{ echo \"::add-mask::$K\"; }\necho \"$K\"", 0),
        (
            "mask in a branch and then outside it",
            true,
            "if a; then echo \"::add-mask::$K\"; fi\necho \"::add-mask::$K\"\necho \"$K\"",
            0,
        ),
        ("a cut of a masked value is not masked", true, "echo \"::add-mask::$K\"\ncat <<EOF\n${K:0:3}\nEOF", 1),
        ("redirected to a file", true, "echo \"$K\" > f", 0),
        ("piped to a command that counts", true, "echo \"$K\" | wc -c", 0),
        ("into GITHUB_ENV", true, "echo \"k=$K\" >> \"$GITHUB_ENV\"", 0),
        ("as a header of curl", true, "curl -H \"Authorization: $K\" https://example.com", 0),
        ("as an argument", true, "./deploy \"$K\"", 0),
        ("piped to tee", true, "echo \"$K\" | tee f", 0),
        ("the length of the value in a heredoc", true, "cat <<EOF\n${#K}\nEOF", 0),
        ("printf -v alone", true, "printf -v OUT '%s' \"$K\"", 0),
        ("a quoted heredoc", true, "cat <<'EOF'\n$K\nEOF", 0),
        ("single quotes", true, "echo '$K'", 0),
        ("a process substitution", true, "echo <(echo \"$K\")", 0),
        ("reassigned", true, "K=literal\necho \"$K\"", 0),
        ("set -x turned off", false, "set -x\nset +x\nK=$(jq -r .k <<<\"$CREDS\")\n", 0),
        ("a subshell assignment", false, "OUT=$(KEY=$(jq -r .k <<<\"$CREDS\"); echo done)\necho \"$KEY\"", 0),
        ("a here-string substitution that is an input", true, "jq . <<<\"$(echo \"$K\")\" > /dev/null", 0),
        ("the secret", false, "echo \"$CREDS\"", 0),
        ("a copy of the secret", false, "C=\"$CREDS\"\necho \"$C\"", 0),
        ("the secret in a text", false, "L=\"x:$CREDS\"\necho \"$L\"", 0),
        ("a default", false, "D=${CREDS:-none}\necho \"$D\"", 0),
        (
            "the answer of a service",
            false,
            "S=$(curl -s -u \"$CREDS\" https://example.com | jq -r .id)\necho \"$S\"",
            0,
        ),
        ("a hash", false, "H=$(sha256sum <<<\"$CREDS\")\necho \"$H\"", 0),
        ("a count", false, "N=$(echo \"$CREDS\" | wc -c)\necho \"$N\"", 0),
    ];
    let mut failed = Vec::new();
    for (what, with_k, snippet, want) in tests {
        let body = if *with_k { format!("{K}{snippet}") } else { snippet.to_string() };
        let mut src = "on: push\nenv:\n  CREDS: ${{ secrets.CREDENTIALS }}\njobs:\n  t:\n    runs-on: ubuntu-latest\n    steps:\n      - run: |\n".to_string();
        for line in body.split('\n') {
            src += &format!("          {line}\n");
        }
        let errs = lint(&[&FACTORY], &src, "profile: pedantic\n");
        let got = errs.iter().filter(|e| e.id == "unredacted-secrets" && e.message.contains("extracted from")).count();
        if got != *want {
            failed.push(format!("{what}: want {want} findings, got {got} for:\n{body}\n{errs:?}"));
        }
    }
    assert!(failed.is_empty(), "{}", failed.join("\n"));
}
