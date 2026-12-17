//! Tests of the small shared helpers.

use super::*;
use jactionlint_expr::parse_expression;
use jactionlint_shell::runscript::analyze;

#[test]
fn texts() {
    assert_eq!(quote("a\"b"), "\"a\"b\"");
    assert!(word_set(" a  b\tc ").contains("b"));
    assert_eq!(
        sanitize_expressions_in_script("if ${{ a }}; then ${{ b }} fi ${{ c"),
        "if ________; then ________ fi ${{ c"
    );
    assert_eq!(sanitize_expressions_in_script("plain"), "plain");
    assert!(is_copilot_setup_steps(".github/workflows/Copilot-Setup-Steps.YML"));
    assert!(!is_copilot_setup_steps(".github/workflows/ci.yml"));
    // the path shown on Windows has `\`, a name character elsewhere
    assert_eq!(is_copilot_setup_steps(r".github\workflows\copilot-setup-steps.yml"), cfg!(windows));
}

#[test]
fn lines() {
    assert_eq!(first_key_line(b"\xef\xbb\xbf# c\n---\n\non: push\n"), Some(4));
    assert_eq!(first_key_line(b"%YAML 1.2\n---\njobs:\n"), Some(3));
    assert_eq!(first_key_line(b"{on: push}\n"), None);
    assert_eq!(first_key_line(b"  on: push\n"), None);
    assert_eq!(first_key_line(b""), None);
    assert_eq!(first_key_line(b"# only\n"), None);
    assert_eq!(next_line_start(b"a\nb", 1), Some(2));
    assert_eq!(next_line_start(b"a\n", 1), None);
    assert_eq!(next_line_start(b"a", 1), None);
}

#[test]
fn secret_refs() {
    let caps: Vec<(String, String)> = SECRET_REF_RE
        .captures_iter("secrets.A, SECRETS [ 'B' ], toJSON(secrets), secrets[x], mysecrets.C, ésecrets.D")
        .map(|c| (c.get(1).map_or("", |m| m.as_str()).to_string(), c.get(2).map_or("", |m| m.as_str()).to_string()))
        .collect();
    // `ésecrets` has a word boundary before `s` in ASCII, as in Go
    assert_eq!(
        caps,
        [
            ("A".into(), "".into()),
            ("".into(), "B".into()),
            ("".into(), "".into()),
            ("".into(), "".into()),
            ("D".into(), "".into())
        ]
    );
}

fn script_command(src: &str) -> Command {
    analyze(src, "bash").unwrap().commands[0].clone()
}

#[test]
fn commands() {
    let c = script_command("git -C dir -c a=b push origin main");
    assert_eq!(git_command(&c), Some(("push", vec!["origin", "main"])));
    assert_eq!(git_command(&script_command("git -C")), None);
    assert_eq!(git_command(&script_command("gh pr")), None);
    let set = |src: &str, long: &str, letter: Option<u8>| set_option(&script_command(src).args, long, letter);
    assert_eq!(set("set -eo pipefail", "pipefail", None), Some(true));
    assert_eq!(set("set +o pipefail", "pipefail", None), Some(false));
    assert_eq!(set("set -e", "errexit", Some(b'e')), Some(true));
    assert_eq!(set("set -x -- -e", "errexit", Some(b'e')), None);
}

#[test]
fn runners() {
    assert_eq!(larger_runner_compat("Ubuntu-Latest-8-Cores"), default_runner_os_compat("ubuntu-latest"));
    assert_eq!(larger_runner_compat("macos-14-xlarge"), default_runner_os_compat("macos-14"));
    assert!(larger_runner_compat("ubuntu-latest").is_none());
    assert!(larger_runner_compat("my-runner-8-cores").is_none());
}

#[test]
fn expressions() {
    let (n, _) = parse_expression("github.event.x}}").unwrap();
    assert!(matches!(chain_root(&n), Some(ExprNode::Variable { name, .. }) if name == "github"));
    let (n, _) = parse_expression("fromJSON(x).y}}").unwrap();
    assert!(chain_root(&n).is_none());
    assert_eq!(
        untrusted_value("${{ github.event.pull_request.head.sha }}").as_deref(),
        Some("github.event.pull_request.head.sha")
    );
    assert_eq!(untrusted_value("refs/pull/1/merge").as_deref(), Some("refs/pull/1/merge"));
    assert_eq!(untrusted_value("${{ github.sha }}"), None);
    let s = Str { value: "${{ github.head_ref }}".into(), ..Default::default() };
    assert_eq!(untrusted_string(&s).as_deref(), Some("github.head_ref"));
    let (refs, _) = string_expr_refs("${{ needs.a.outputs.x }}");
    assert!(refs_read(&refs, &["needs", "a"]));
    assert!(!refs_read(&refs, &["needs", "b"]));
}

#[test]
fn workflow_call_only() {
    let parse = |src: &str| jactionlint_workflow::parse(src).0.unwrap();
    let job = "jobs:\n  j:\n    runs-on: ubuntu-latest\n    steps:\n      - run: echo\n";
    assert!(only_workflow_call(&parse(&format!("on: workflow_call\n{job}"))));
    assert!(!only_workflow_call(&parse(&format!("on: [workflow_call, push]\n{job}"))));
}
