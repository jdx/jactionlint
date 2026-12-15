use jactionlint_core::Error;

use super::*;
use crate::pass::Visitor;

fn lint(src: &str) -> Vec<Error> {
    let (w, errs) = jactionlint_workflow::parse(src);
    assert!(errs.is_empty(), "{errs:?}");
    let mut r = RuleGhWithoutToken::new();
    let mut v = Visitor::new();
    v.add_pass(&mut r);
    v.visit(&w.unwrap()).unwrap();
    r.base.take_errs()
}

fn job(runs_on: &str, rest: &str) -> String {
    format!("on: push\njobs:\n  a:\n    runs-on: {runs_on}\n{rest}")
}

#[test]
fn gh_without_token() {
    let tests: Vec<(&str, String, &[usize])> = vec![
        ("plain command", job("ubuntu-latest", "    steps:\n      - run: gh pr list\n"), &[6]),
        ("second line of a script", job("ubuntu-latest", "    steps:\n      - run: |\n          echo hi\n          gh release create v1\n"), &[8]),
        ("one finding for each step", job("ubuntu-latest", "    steps:\n      - run: |\n          gh pr list\n          gh pr view 1\n"), &[7]),
        ("one finding for each step, two steps", job("ubuntu-latest", "    steps:\n      - run: gh pr list\n      - run: gh pr view 1\n"), &[6, 7]),
        ("sudo", job("ubuntu-latest", "    steps:\n      - run: sudo gh pr list\n"), &[6]),
        ("in a condition", job("ubuntu-latest", "    steps:\n      - run: if gh pr view 1; then echo y; fi\n"), &[6]),
        ("gh api", job("ubuntu-latest", "    steps:\n      - run: gh api repos/a/b\n"), &[6]),
        ("windows with bash", job("windows-latest", "    steps:\n      - run: gh pr list\n        shell: bash\n"), &[6]),
        ("matrix of hosted runners", job("${{ matrix.os }}", "    strategy:\n      matrix:\n        os: [ubuntu-latest, macos-latest]\n    steps:\n      - run: gh pr list\n"), &[9]),
        ("larger runner label", job("ubuntu-latest-8-cores", "    steps:\n      - run: gh pr list\n"), &[6]),
        ("step env", job("ubuntu-latest", "    steps:\n      - run: gh pr list\n        env:\n          GH_TOKEN: ${{ github.token }}\n"), &[]),
        ("step env GITHUB_TOKEN", job("ubuntu-latest", "    steps:\n      - run: gh pr list\n        env:\n          GITHUB_TOKEN: ${{ github.token }}\n"), &[]),
        ("enterprise token", job("ubuntu-latest", "    steps:\n      - run: gh pr list\n        env:\n          GH_HOST: ghe.example.com\n          GH_ENTERPRISE_TOKEN: ${{ secrets.T }}\n"), &[]),
        ("job env", job("ubuntu-latest", "    env:\n      GH_TOKEN: ${{ github.token }}\n    steps:\n      - run: gh pr list\n"), &[]),
        ("workflow env", "on: push\nenv:\n  GH_TOKEN: ${{ github.token }}\njobs:\n  a:\n    runs-on: ubuntu-latest\n    steps:\n      - run: gh pr list\n".to_string(), &[]),
        ("container env", job("ubuntu-latest", "    container:\n      image: alpine\n      env:\n        GH_TOKEN: x\n    steps:\n      - run: gh pr list\n"), &[]),
        ("env of another step does not count", job("ubuntu-latest", "    steps:\n      - run: echo\n        env:\n          GH_TOKEN: ${{ github.token }}\n      - run: gh pr list\n"), &[9]),
        ("env as an expression", job("ubuntu-latest", "    env: ${{ fromJSON(vars.ENV) }}\n    steps:\n      - run: gh pr list\n"), &[]),
        ("prefix assignment", job("ubuntu-latest", "    steps:\n      - run: GH_TOKEN=${{ github.token }} gh pr list\n"), &[]),
        ("env wrapper", job("ubuntu-latest", "    steps:\n      - run: env GH_TOKEN=${{ github.token }} gh pr list\n"), &[]),
        ("exported in the script", job("ubuntu-latest", "    steps:\n      - run: |\n          export GH_TOKEN=${{ github.token }}\n          gh pr list\n"), &[]),
        ("token passed on the command line", job("ubuntu-latest", "    steps:\n      - run: echo ${{ github.token }} | gh auth login --with-token\n"), &[]),
        ("github env of an earlier step", job("ubuntu-latest", "    steps:\n      - run: echo \"GH_TOKEN=${{ steps.t.outputs.token }}\" >> \"$GITHUB_ENV\"\n      - run: gh pr list\n"), &[]),
        ("github env of a later step", job("ubuntu-latest", "    steps:\n      - run: gh pr list\n      - run: echo \"GH_TOKEN=x\" >> \"$GITHUB_ENV\"\n"), &[6]),
        ("exportVariable of an earlier step", job("ubuntu-latest", "    steps:\n      - uses: actions/github-script@v7\n        with:\n          script: core.exportVariable('GH_TOKEN', 'x')\n      - run: gh pr list\n"), &[]),
        ("local action before", job("ubuntu-latest", "    steps:\n      - uses: ./.github/actions/setup\n      - run: gh pr list\n"), &[]),
        ("third party action before", job("ubuntu-latest", "    steps:\n      - uses: actions/checkout@v4\n      - run: gh pr list\n"), &[7]),
        ("auth login in an earlier step", job("ubuntu-latest", "    steps:\n      - run: gh auth login --with-token < token.txt\n      - run: gh pr list\n"), &[]),
        ("auth status", job("ubuntu-latest", "    steps:\n      - run: gh auth status\n"), &[]),
        ("hosts.yml", job("ubuntu-latest", "    steps:\n      - run: |\n          cp hosts.yml ~/.config/gh/hosts.yml\n          gh pr list\n"), &[]),
        ("version", job("ubuntu-latest", "    steps:\n      - run: gh --version\n"), &[]),
        ("help flag", job("ubuntu-latest", "    steps:\n      - run: gh pr list --help\n"), &[]),
        ("help", job("ubuntu-latest", "    steps:\n      - run: gh help\n"), &[]),
        ("completion", job("ubuntu-latest", "    steps:\n      - run: gh completion -s bash\n"), &[]),
        ("config", job("ubuntu-latest", "    steps:\n      - run: gh config set prompt disabled\n"), &[]),
        ("extension", job("ubuntu-latest", "    steps:\n      - run: gh extension install owner/gh-x\n"), &[]),
        ("command of an extension", job("ubuntu-latest", "    steps:\n      - run: gh my-extension foo\n"), &[]),
        ("no arguments", job("ubuntu-latest", "    steps:\n      - run: gh\n"), &[]),
        ("echo", job("ubuntu-latest", "    steps:\n      - run: echo \"gh pr list\"\n"), &[]),
        ("comment", job("ubuntu-latest", "    steps:\n      - run: |\n          # gh pr list\n          echo x\n"), &[]),
        ("heredoc", job("ubuntu-latest", "    steps:\n      - run: |\n          cat <<EOF\n          gh pr list\n          EOF\n"), &[]),
        ("command -v", job("ubuntu-latest", "    steps:\n      - run: command -v gh\n"), &[]),
        ("brew install", job("ubuntu-latest", "    steps:\n      - run: brew install gh\n"), &[]),
        ("argument of ssh", job("ubuntu-latest", "    steps:\n      - run: ssh host gh pr list\n"), &[]),
        ("a script of gh in the name of a file", job("ubuntu-latest", "    steps:\n      - run: ./gh-wrapper.sh pr list\n"), &[]),
        ("variable", job("ubuntu-latest", "    steps:\n      - run: $GH pr list\n"), &[]),
        ("dynamic subcommand", job("ubuntu-latest", "    steps:\n      - run: gh $SUB list\n"), &[]),
        ("self-hosted", job("[self-hosted, linux]", "    steps:\n      - run: gh pr list\n"), &[]),
        ("self-hosted label only", job("self-hosted", "    steps:\n      - run: gh pr list\n"), &[]),
        ("custom label", job("my-runners", "    steps:\n      - run: gh pr list\n"), &[]),
        ("hosted and custom label", job("[ubuntu-latest, gpu]", "    steps:\n      - run: gh pr list\n"), &[]),
        ("runner group", job("\n      group: my-group", "    steps:\n      - run: gh pr list\n"), &[]),
        ("expression", job("${{ inputs.runner }}", "    steps:\n      - run: gh pr list\n"), &[]),
        ("matrix with a self-hosted runner", job("${{ matrix.os }}", "    strategy:\n      matrix:\n        os: [ubuntu-latest, self-hosted]\n    steps:\n      - run: gh pr list\n"), &[]),
        ("matrix with an expression", job("${{ matrix.os }}", "    strategy:\n      matrix:\n        os: ${{ fromJSON(vars.OS) }}\n    steps:\n      - run: gh pr list\n"), &[]),
        ("matrix with a value that has no row", job("${{ matrix.os }}", "    strategy:\n      matrix:\n        v: [1]\n    steps:\n      - run: gh pr list\n"), &[]),
        ("windows default shell is pwsh", job("windows-latest", "    steps:\n      - run: gh pr list\n"), &[]),
        ("matrix with windows and the default shell", job("${{ matrix.os }}", "    strategy:\n      matrix:\n        os: [ubuntu-latest, windows-latest]\n    steps:\n      - run: gh pr list\n"), &[]),
        ("pwsh", job("ubuntu-latest", "    steps:\n      - run: gh pr list\n        shell: pwsh\n"), &[]),
        ("python", job("ubuntu-latest", "    steps:\n      - run: gh pr list\n        shell: python\n"), &[]),
    ];
    for (what, src, lines) in tests {
        let have: Vec<usize> = lint(&src).iter().map(|e| e.line).collect();
        assert_eq!(have, lines, "{what}");
    }
}

#[test]
fn gh_without_token_message_and_position() {
    let src = "on: push\njobs:\n  a:\n    runs-on: ubuntu-latest\n    steps:\n      - run: |\n          echo \"éé\"; gh pr list --state open\n";
    let errs = lint(src);
    assert_eq!(errs.len(), 1, "{errs:?}");
    let e = &errs[0];
    assert_eq!((e.line, e.column), (7, 22));
    assert!(e.message.starts_with("command \"gh pr list\" stops with"), "{}", e.message);
    assert!(e.fix.is_none(), "a fixer must not invent a token");
}
