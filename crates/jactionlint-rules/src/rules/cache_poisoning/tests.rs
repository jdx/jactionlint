//! The tests of rule_cache_poisoning_test.go, rule_cache_poisoning_credentials_test.go,
//! rule_cache_poisoning_gaps_test.go, rule_cache_poisoning_ramsey_test.go and rule_cache_poisoning_zizmor_gap_test.go.

use std::path::PathBuf;
use std::sync::Arc;
use std::sync::atomic::{AtomicUsize, Ordering};

use jactionlint_config::parse_config;
use jactionlint_core::Error;
use jactionlint_workflow::graph::CallGraph;

use super::credentials::credential_path;
use super::*;
use crate::pass::Visitor;

/// Runs the rule on the workflow, or on the action when `action` is set, with the configuration.
fn run(cfg: &str, root: &str, mut w: Workflow) -> Vec<Error> {
    let mut r = RuleCachePoisoning::new(root);
    r.base.set_config(Arc::new(parse_config(cfg.as_bytes()).unwrap()));
    w.source = String::new();
    let mut v = Visitor::new();
    v.add_pass(&mut r);
    v.visit(&w).unwrap();
    r.base.take_errs()
}

fn parse(src: &str) -> Workflow {
    // a syntax error (`if: !success()` is a YAML tag) is reported by the parser, the rule sees the rest
    jactionlint_workflow::parse(src).0.unwrap()
}

const CFG: &str = "rules:\n  cache-poisoning: error\n";

/// `lintCacheWorkflow`: the findings of the workflow as a file of the repository at root ("" for none).
fn lint_root(root: &str, src: &str) -> usize {
    run(CFG, root, parse(src)).len()
}

/// `cacheCount`.
fn count(pedantic: bool, src: &str) -> usize {
    let opt = if pedantic { "    pedantic: true\n" } else { "" };
    let cfg = format!("profile: correctness\nrules:\n  cache-poisoning:\n    level: error\n{opt}");
    run(&cfg, "", parse(src)).len()
}

/// A directory of its own for a test (`t.TempDir`), removed when it is dropped.
struct TempDir(PathBuf);

impl TempDir {
    fn new() -> TempDir {
        static N: AtomicUsize = AtomicUsize::new(0);
        let p = std::env::temp_dir().join(format!(
            "jactionlint-cache-poisoning-{}-{}",
            std::process::id(),
            N.fetch_add(1, Ordering::Relaxed)
        ));
        std::fs::create_dir_all(&p).unwrap();
        TempDir(p)
    }

    fn path(&self) -> &str {
        self.0.to_str().unwrap()
    }

    fn write(&self, name: &str, body: &str) {
        let p = self.0.join(name);
        std::fs::create_dir_all(p.parent().unwrap()).unwrap();
        std::fs::write(p, body).unwrap();
    }
}

impl Drop for TempDir {
    fn drop(&mut self) {
        let _ = std::fs::remove_dir_all(&self.0);
    }
}

/// Lints the action of .github/actions/x, which the workflow ci.yml of the repository calls.
fn lint_action(caller: &str, action: &str) -> usize {
    let root = TempDir::new();
    root.write(".git/HEAD", "");
    root.write(".github/workflows/ci.yml", caller);
    root.write(".github/actions/x/action.yml", action);
    let g = CallGraph::new(root.path());
    let (w, errs) = jactionlint_workflow::parse_action(action);
    assert!(errs.is_empty(), "{errs:?}");
    let mut w = w.unwrap();
    w.action.as_mut().unwrap().callers = Some(g.callers_of(".github/actions/x"));
    run("rules:\n  cache-poisoning: warn\n", root.path(), w).len()
}

fn check(cases: &[(&str, String, usize)], f: impl Fn(&str) -> usize) {
    for (name, src, want) in cases {
        assert_eq!(f(src), *want, "{name}\n{src}");
    }
}

#[test]
fn tag_filters() {
    const TAIL: &str = "jobs:\n  j:\n    runs-on: ubuntu-latest\n    steps:\n      - uses: Swatinem/rust-cache@v2\n";
    let cases = [
        ("a tag pattern", "on:\n  push:\n    tags: ['v*']\n", 1),
        ("every tag excluded", "on:\n  push:\n    tags: ['!**']\n", 0),
        ("negative patterns only", "on:\n  push:\n    tags: ['!v1', '!v2']\n", 0),
        ("a pattern and then everything excluded", "on:\n  push:\n    tags: ['v*', '!**']\n", 0),
        ("a pattern with an exception", "on:\n  push:\n    tags: ['v*', '!v1-beta']\n", 1),
        ("an exception before the pattern", "on:\n  push:\n    tags: ['!v1-beta', 'v*']\n", 1),
        (
            "the release event next to excluded tags",
            "on:\n  release:\n    types: [published]\n  push:\n    tags: ['!**']\n",
            1,
        ),
    ];
    let cases: Vec<_> = cases.iter().map(|(n, on, w)| (*n, format!("{on}{TAIL}"), *w)).collect();
    check(&cases, |s| lint_root("", s));
}

#[test]
fn checks_that_cannot_publish() {
    const ON: &str = "on:\n  push:\n    tags: ['v*']\n";
    const RC: &str = "      - uses: Swatinem/rust-cache@v2\n";
    let job =
        |extra: &str, steps: &str| format!("jobs:\n  j:\n    runs-on: ubuntu-latest\n{extra}    steps:\n{RC}{steps}");
    let ra = "permissions: read-all\n";
    let cases = [
        ("no permissions: the token may write", format!("{ON}{}", job("", "")), 1),
        ("read-all", format!("{ON}{ra}{}", job("", "")), 0),
        ("contents read", format!("{ON}permissions:\n  contents: read\n{}", job("", "")), 0),
        ("no permissions at all", format!("{ON}permissions: {{}}\n{}", job("", "")), 0),
        ("contents write", format!("{ON}permissions:\n  contents: write\n{}", job("", "")), 1),
        ("write-all", format!("{ON}permissions: write-all\n{}", job("", "")), 1),
        ("a job that writes", format!("{ON}{ra}{}", job("    permissions:\n      packages: write\n", "")), 1),
        (
            "a job that drops the write permission of the workflow",
            format!("{ON}permissions: write-all\n{}", job("    permissions: read-all\n", "")),
            0,
        ),
        ("an environment", format!("{ON}{ra}{}", job("    environment: production\n", "")), 1),
        (
            "a secret of the repository",
            format!(
                "{ON}{ra}{}",
                job("", "      - run: ./deploy\n        env:\n          TOKEN: ${{ secrets.DEPLOY_TOKEN }}\n")
            ),
            1,
        ),
        (
            "a secret of the workflow env",
            format!("{ON}{ra}env:\n  T: ${{{{ secrets.NPM_TOKEN }}}}\n{}", job("", "")),
            1,
        ),
        (
            "an input with a secret",
            format!(
                "{ON}{ra}{}",
                job("", "      - uses: some/action@v1\n        with:\n          t: ${{ secrets.X }}\n")
            ),
            1,
        ),
        ("all the secrets", format!("{ON}{ra}{}", job("", "      - run: echo '${{ toJSON(secrets) }}'\n")), 1),
        (
            "only the token of the workflow",
            format!(
                "{ON}{ra}{}",
                job("", "      - run: ./check\n        env:\n          GH_TOKEN: ${{ secrets.GITHUB_TOKEN }}\n")
            ),
            0,
        ),
        (
            "only the token of the workflow, in brackets",
            format!(
                "{ON}{ra}{}",
                job("", "      - run: ./check\n        env:\n          GH_TOKEN: ${{ secrets['GITHUB_TOKEN'] }}\n")
            ),
            0,
        ),
        (
            "another secret, in brackets",
            format!(
                "{ON}{ra}{}",
                job("", "      - run: ./check\n        env:\n          GH_TOKEN: ${{ secrets['NPM_TOKEN'] }}\n")
            ),
            1,
        ),
        (
            "a publishing job is judged with the tag of the run",
            format!(
                "{ON}{ra}jobs:\n  j:\n    runs-on: ubuntu-latest\n    steps:\n      - run: npm publish\n      - uses: actions/setup-node@v4\n        if: github.ref_type == 'tag'\n        with:\n          cache: npm\n"
            ),
            1,
        ),
        ("a publishing command", format!("{ON}{ra}{}", job("", "      - run: cargo publish\n")), 1),
        (
            "a publishing action",
            format!("{ON}{ra}{}", job("", "      - uses: pypa/gh-action-pypi-publish@release/v1\n")),
            1,
        ),
        ("the release event always counts", format!("on:\n  release:\n    types: [published]\n{ra}{}", job("", "")), 1),
    ];
    check(&cases, |s| lint_root("", s));
}

#[test]
fn automatic_caches() {
    const HEAD: &str = "on:\n  release:\n    types: [published]\njobs:\n  j:\n    runs-on: ubuntu-latest\n    steps:\n";
    const SHA: &str = "49933ea5288caeca8642d1e84afbd3f7d6820020";
    let v5 = "      - uses: actions/setup-node@v5\n";
    let v6 = "      - uses: actions/setup-node@v6\n";
    // package.json of the repository, "-" for a repository without one, "" for no repository
    let sha_step = format!("      - uses: actions/setup-node@{SHA} # v4.4.0\n");
    let cases: Vec<(&str, &str, &str, usize)> = vec![
        ("no repository to look at", "", v5, 1),
        ("v4 has no automatic cache", "", "      - uses: actions/setup-node@v4\n", 0),
        (
            "opted out",
            "",
            "      - uses: actions/setup-node@v5\n        with:\n          package-manager-cache: false\n",
            0,
        ),
        ("a package manager is named", r#"{"packageManager": "pnpm@9.0.0"}"#, v5, 1),
        ("v6 caches npm only", r#"{"packageManager": "pnpm@9.0.0"}"#, v6, 0),
        ("v6 and npm", r#"{"packageManager": "npm@10.0.0"}"#, v6, 1),
        ("devEngines", r#"{"devEngines": {"packageManager": {"name": "npm"}}}"#, v6, 1),
        ("v5 reads only the top-level field", r#"{"devEngines": {"packageManager": {"name": "npm"}}}"#, v5, 0),
        (
            "v6 reads devEngines before the top-level field",
            r#"{"packageManager": "pnpm@9.0.0", "devEngines": {"packageManager": {"name": "npm"}}}"#,
            v6,
            1,
        ),
        (
            "v6 and a list in devEngines",
            r#"{"devEngines": {"packageManager": [{"name": "pnpm"}, {"name": "npm"}]}}"#,
            v6,
            1,
        ),
        ("v6 and a caret in the top-level field", r#"{"packageManager": "^npm@10"}"#, v6, 1),
        ("v5 needs a version after the name", r#"{"packageManager": "pnpm"}"#, v5, 0),
        ("no package manager in package.json", r#"{"name": "x"}"#, v5, 0),
        ("no package.json", "-", v5, 0),
        ("a commit with the version in its comment", r#"{"packageManager": "npm@10.0.0"}"#, &sha_step, 0),
        (
            "buildx with a version",
            "",
            "      - uses: docker/setup-buildx-action@v3\n        with:\n          version: v0.19.0\n",
            1,
        ),
        ("buildx without a version: the runner has it", "", "      - uses: docker/setup-buildx-action@v3\n", 0),
        (
            "buildx without the binary cache",
            "",
            "      - uses: docker/setup-buildx-action@v3\n        with:\n          cache-binary: false\n",
            0,
        ),
        ("buildx v2", "", "      - uses: docker/setup-buildx-action@v2\n", 0),
    ];
    for (name, pkg, step, want) in cases {
        let dir = TempDir::new();
        let root = match pkg {
            "" => "",
            "-" => dir.path(),
            _ => {
                dir.write("package.json", pkg);
                dir.path()
            }
        };
        assert_eq!(lint_root(root, &format!("{HEAD}{step}")), want, "{name}");
    }
}

#[test]
fn gates_of_restore_switches() {
    const HEAD: &str = "on:\n  push:\n    tags: ['v*']\njobs:\n  j:\n    runs-on: ubuntu-latest\n    steps:\n";
    let off = "${{ !startsWith(github.ref, 'refs/tags/') }}";
    let on = "${{ startsWith(github.ref, 'refs/tags/') }}";
    let cases = [
        (
            "buildx binary cached",
            "      - uses: docker/setup-buildx-action@v3\n        with:\n          version: latest\n".to_string(),
            1,
        ),
        (
            "buildx binary cache off on tags",
            format!("      - uses: docker/setup-buildx-action@v3\n        with:\n          cache-binary: {off}\n"),
            0,
        ),
        (
            "buildx binary cache on",
            format!(
                "      - uses: docker/setup-buildx-action@v3\n        with:\n          version: latest\n          cache-binary: {on}\n"
            ),
            1,
        ),
        (
            "node automatic cache off on tags",
            format!("      - uses: actions/setup-node@v5\n        with:\n          package-manager-cache: {off}\n"),
            0,
        ),
        (
            "node automatic cache on",
            format!("      - uses: actions/setup-node@v5\n        with:\n          package-manager-cache: {on}\n"),
            1,
        ),
        (
            "node automatic cache off next to cache: false",
            format!(
                "      - uses: actions/setup-node@v5\n        with:\n          cache: false\n          package-manager-cache: {off}\n"
            ),
            0,
        ),
        (
            "node automatic cache on next to cache: false",
            format!(
                "      - uses: actions/setup-node@v5\n        with:\n          cache: false\n          package-manager-cache: {on}\n"
            ),
            1,
        ),
        (
            "the ref of a pushed tag from the payload",
            "      - uses: Swatinem/rust-cache@v2\n        if: startsWith(github.event.ref, 'refs/tags/')\n"
                .to_string(),
            1,
        ),
        (
            "the ref of a pushed tag from the payload, negated",
            "      - uses: Swatinem/rust-cache@v2\n        if: ${{ !startsWith(github.event.ref, 'refs/tags/') }}\n"
                .to_string(),
            0,
        ),
        (
            "node explicit cache is not switched off by it",
            format!(
                "      - uses: actions/setup-node@v5\n        with:\n          cache: npm\n          package-manager-cache: {off}\n"
            ),
            1,
        ),
    ];
    let cases: Vec<_> = cases.into_iter().map(|(n, s, w)| (n, format!("{HEAD}{s}"), w)).collect();
    check(&cases, |s| lint_root("", s));
}

#[test]
fn unknown_payload_ref_does_not_hide_the_cache() {
    // the payload of a release has no ref, so the condition cannot be evaluated: it must not count as a gate
    const HEAD: &str = "on:\n  release:\n    types: [published]\njobs:\n  j:\n    runs-on: ubuntu-latest\n    steps:\n";
    for cond in ["startsWith(github.event.ref, 'refs/tags/')", "github.event.ref == 'refs/tags/v1'"] {
        let src = format!("{HEAD}      - uses: Swatinem/rust-cache@v2\n        if: {cond}\n");
        assert_eq!(lint_root("", &src), 1, "{cond}");
    }
}

#[test]
fn tag_only_push_has_no_branch_run() {
    const HEAD: &str = "permissions: read-all\njobs:\n  j:\n    runs-on: ubuntu-latest\n    steps:\n";
    const STEP: &str =
        "      - uses: Swatinem/rust-cache@v2\n        if: ${{ !startsWith(github.event.ref, 'refs/tags/') }}\n";
    const TAIL: &str = "      - run: docker push example/img\n";
    // the only run of this workflow is a tag push, so a step kept away from tags never restores the cache
    assert_eq!(lint_root("", &format!("on:\n  push:\n    tags: ['v*']\n{HEAD}{STEP}{TAIL}")), 0);
    // with a branch filter a branch is pushed too, and the step runs there
    assert_eq!(lint_root("", &format!("on:\n  push:\n    branches: [main]\n    tags: ['v*']\n{HEAD}{STEP}{TAIL}")), 1);
}

#[test]
fn branch_push_knows_its_ref_is_not_a_tag() {
    const HEAD: &str = "on:\n  push:\n    branches: [main]\njobs:\n  j:\n    runs-on: ubuntu-latest\n    permissions: read-all\n    steps:\n";
    const TAIL: &str = "      - run: docker push example/img\n";
    let rc = "      - uses: Swatinem/rust-cache@v2\n        if: ";
    let cases = [
        ("step for tags only, payload ref", format!("{rc}startsWith(github.event.ref, 'refs/tags/')\n"), 0),
        ("step for tags only, ref", format!("{rc}startsWith(github.ref, 'refs/tags/')\n"), 0),
        (
            "input for tags only",
            "      - uses: docker/setup-buildx-action@v3\n        with:\n          cache-binary: ${{ startsWith(github.event.ref, 'refs/tags/') }}\n".to_string(),
            0,
        ),
        ("step for tags only, equality", format!("{rc}github.event.ref == 'refs/tags/v1'\n"), 0),
        ("step for branches", format!("{rc}startsWith(github.event.ref, 'refs/heads/')\n"), 1),
        ("step for one branch", format!("{rc}github.event.ref == 'refs/heads/main'\n"), 1),
        ("step not for tags", format!("{rc}${{{{ !startsWith(github.event.ref, 'refs/tags/') }}}}\n"), 1),
    ];
    let cases: Vec<_> = cases.into_iter().map(|(n, s, w)| (n, format!("{HEAD}{s}{TAIL}"), w)).collect();
    check(&cases, |s| lint_root("", s));
}

#[test]
fn push_without_ref_filter_also_gets_tags() {
    const MID: &str = "permissions: read-all\njobs:\n  j:\n    runs-on: ubuntu-latest\n    steps:\n";
    const STEP: &str = "      - uses: Swatinem/rust-cache@v2\n        if: startsWith(github.ref, 'refs/tags/')\n      - run: docker push example/img\n";
    let cases = [
        ("no filter", "on: push\n", 1),
        ("paths only", "on:\n  push:\n    paths: ['src/**']\n", 1),
        ("branches only", "on:\n  push:\n    branches: [main]\n", 0),
        ("branches-ignore only", "on:\n  push:\n    branches-ignore: [dev]\n", 0),
        ("branches and tags", "on:\n  push:\n    branches: [main]\n    tags: ['v*']\n", 1),
        ("tags-ignore only", "on:\n  push:\n    tags-ignore: ['v0*']\n", 1),
        ("tags only", "on:\n  push:\n    tags: ['v*']\n", 1),
    ];
    let cases: Vec<_> = cases.iter().map(|(n, on, w)| (*n, format!("{on}{MID}{STEP}"), *w)).collect();
    check(&cases, |s| lint_root("", s));
}

#[test]
fn caller_input_expressions() {
    // setup-uv restores its cache unless "enable-cache" is false
    const ACTION: &str = "name: x\ndescription: d\ninputs:\n  cache:\n    description: c\n    default: 'true'\nruns:\n  using: composite\n  steps:\n    - uses: astral-sh/setup-uv@v6\n      with:\n        enable-cache: ${{ inputs.cache }}\n";
    let caller = |on: &str, with: &str| {
        format!("{on}jobs:\n  j:\n    runs-on: ubuntu-latest\n    steps:\n      - uses: ./.github/actions/x\n{with}")
    };
    const RELEASE: &str = "on:\n  release:\n    types: [published]\n";
    const TAGS: &str = "on:\n  push:\n    tags: ['v*']\n";
    const BOTH: &str = "on:\n  release:\n    types: [published]\n  push:\n    branches: [main]\n    tags: ['v*']\n";
    let with = |v: &str| format!("        with:\n          cache: {v}\n");
    let cases = [
        ("literal false", caller(RELEASE, &with("false")), 0),
        ("not a tag ref", caller(TAGS, &with("${{ !startsWith(github.ref, 'refs/tags/') }}")), 0),
        (
            "not a tag ref on release and tag push",
            caller(BOTH, &with("${{ !startsWith(github.ref, 'refs/tags/') }}")),
            0,
        ),
        ("event is not release", caller(RELEASE, &with("${{ github.event_name != 'release' }}")), 0),
        ("ref_type is not tag", caller(BOTH, &with("${{ github.ref_type != 'tag' }}")), 0),
        ("false on one scenario only", caller(BOTH, &with("${{ github.event_name != 'release' }}")), 1),
        ("expression true on the release", caller(RELEASE, &with("${{ startsWith(github.ref, 'refs/tags/') }}")), 1),
        ("expression true", caller(TAGS, &with("${{ true }}")), 1),
        ("unknown expression", caller(RELEASE, &with("${{ vars.CACHE }}")), 1),
        ("unknown input of the caller", caller(RELEASE, &with("${{ inputs.cache }}")), 1),
        ("unknown operand next to a known one", caller(RELEASE, &with("${{ vars.CACHE == 'true' }}")), 1),
        ("string that is not false", caller(RELEASE, &with("${{ github.ref }}")), 1),
        ("text around an expression", caller(RELEASE, &with("x${{ false }}")), 1),
        ("default of the action", caller(RELEASE, ""), 1),
    ];
    check(&cases, |s| lint_action(s, ACTION));

    // an input that switches the cache off when it is true
    const OFF: &str = "name: x\ndescription: d\ninputs:\n  lookup:\n    description: c\n    default: 'false'\nruns:\n  using: composite\n  steps:\n    - uses: Swatinem/rust-cache@v2\n      with:\n        lookup-only: ${{ inputs.lookup }}\n";
    const ON: &str = "on:\n  push:\n    tags: ['v*']\njobs:\n  j:\n    runs-on: ubuntu-latest\n    steps:\n      - uses: ./.github/actions/x\n        with:\n          lookup: ";
    for (v, want) in [
        ("${{ startsWith(github.ref, 'refs/tags/') }}", 0),
        ("${{ !startsWith(github.ref, 'refs/tags/') }}", 1),
        ("${{ vars.LOOKUP }}", 1),
    ] {
        assert_eq!(lint_action(&format!("{ON}{v}\n"), OFF), want, "{v}");
    }
}

#[test]
fn ramsey_ignore_cache() {
    const ACTION: &str = "name: x\ndescription: d\ninputs:\n  ignore:\n    description: c\nruns:\n  using: composite\n  steps:\n    - uses: ramsey/composer-install@v3\n      with:\n        ignore-cache: ${{ inputs.ignore }}\n";
    const ON: &str = "on:\n  release:\n    types: [published]\njobs:\n  j:\n    runs-on: ubuntu-latest\n    steps:\n      - uses: ./.github/actions/x\n";
    let with = |v: &str| format!("{ON}        with:\n          ignore: {v}\n");
    let cases = [
        ("yes turns it off", with("yes"), 0),
        ("Yes turns it off", with("'Yes'"), 0),
        ("1 turns it off", with("1"), 0),
        ("y turns it off", with("y"), 0),
        ("true turns it off", with("'true'"), 0),
        ("True turns it off", with("'True'"), 0),
        ("TRUE does not: the action reads true and True", with("'TRUE'"), 1),
        ("no does not", with("'no'"), 1),
        ("false does not", with("'false'"), 1),
        ("an expression which is true on a release", with("${{ github.event_name == 'release' }}"), 0),
        ("an expression which is false on a release", with("${{ github.event_name != 'release' }}"), 1),
        ("an expression of the string yes", with("${{ 'yes' }}"), 0),
        ("an expression of the string TRUE", with("${{ 'TRUE' }}"), 1),
        ("an expression which is unknown", with("${{ vars.IGNORE }}"), 1),
        ("the default of the action", ON.to_string(), 1),
    ];
    check(&cases, |s| lint_action(s, ACTION));

    // in a step of a workflow the expression of the input is judged by the same list
    for (v, want) in [("${{ 'yes' }}", 0), ("${{ 'TRUE' }}", 1), ("${{ github.event_name == 'release' }}", 0)] {
        let src = format!(
            "on:\n  release:\n    types: [published]\njobs:\n  j:\n    runs-on: ubuntu-latest\n    steps:\n      - uses: ramsey/composer-install@v3\n        with:\n          ignore-cache: {v}\n"
        );
        assert_eq!(count(false, &src), want, "{v}");
    }
}

#[test]
fn release_branches() {
    const TAIL: &str = "jobs:\n  j:\n    runs-on: ubuntu-latest\n    steps:\n      - uses: Swatinem/rust-cache@v2\n";
    let gated = |cond: &str| {
        format!(
            "on:\n  push:\n    branches: ['release/**']\njobs:\n  j:\n    runs-on: ubuntu-latest\n    steps:\n      - uses: Swatinem/rust-cache@v2\n        if: {cond}\n"
        )
    };
    let cases = [
        ("release/**", format!("on:\n  push:\n    branches: ['release/**']\n{TAIL}"), 1),
        ("release-*", format!("on:\n  push:\n    branches: ['release-*', '!release-old']\n{TAIL}"), 1),
        ("main next to a release branch", format!("on:\n  push:\n    branches: [main, 'release/**']\n{TAIL}"), 0),
        ("a name that only starts like it", format!("on:\n  push:\n    branches: [releaser]\n{TAIL}"), 0),
        (
            "read-only token is a check",
            format!("on:\n  push:\n    branches: ['release/**']\npermissions: read-all\n{TAIL}"),
            0,
        ),
        ("gated on the tag", gated("startsWith(github.ref, 'refs/tags/')"), 0),
        ("gated on the ref type tag", gated("github.ref_type == 'tag'"), 0),
        ("gated on the ref type branch", gated("github.ref_type == 'branch'"), 1),
        ("no branch filter", format!("on: push\n{TAIL}"), 0),
    ];
    check(&cases, |s| lint_root("", s));
    for a in ["rust-lang/crates-io-auth-action@v1", "azure/webapps-deploy@v3", "taiki-e/upload-rust-binary-action@v1"] {
        let src = format!(
            "on: push\njobs:\n  j:\n    runs-on: ubuntu-latest\n    steps:\n      - uses: {a}\n      - uses: Swatinem/rust-cache@v2\n"
        );
        assert_eq!(lint_root("", &src), 1, "{a}");
    }
}

#[test]
fn credential_paths() {
    let yes = [
        "~/.docker/config.json",
        "~/.docker",
        "$HOME/.docker/config.json",
        "${HOME}/.docker/",
        "~/.npmrc",
        ".npmrc",
        "./.npmrc",
        "**/.npmrc",
        "~/.ssh",
        "~/.ssh/",
        "~/.ssh/id_ed25519",
        ".git",
        "./.git",
        ".git/",
        "~/.config/gh",
        "~/.config/gh/",
        ".env",
        "**/.env",
        ".env.local",
        "~/.aws",
        "~/.aws/",
        "~/.kube/config",
        "~/.netrc",
        "~/.pypirc",
        "~/.cargo/credentials.toml",
        "~/.m2/settings.xml",
        "~/.aws/credentials",
        "$HOME/.aws/sso/cache",
        "~/.config/gh/hosts.yml",
        "~/.config/gcloud/application_default_credentials.json",
        "~/.azure/accessTokens.json",
        "~/.pgpass",
        "'~/.npmrc'",
        "\"~/.ssh\"",
        "  ~/.npmrc  ",
        "~/.gnupg",
        "~/.config/gcloud",
    ];
    for p in yes {
        assert!(credential_path(p).is_some(), "{p:?} should be a credential path");
    }
    let no = [
        "",
        "~/.cache",
        "~/.npm",
        "node_modules",
        "~/.cargo/registry",
        "~/.cargo",
        "~/.m2/repository",
        "~/.ssh/known_hosts",
        "~/.docker/cli-plugins",
        ".docker",
        ".docker/config.json",
        ".ssh",
        ".aws",
        ".kube/config",
        ".netrc",
        "~/.aws/config",
        "~/.config/gh/config.yml",
        "~/.config/gcloud/logs",
        "~/.azure/commands",
        ".aws/credentials",
        ".env.example",
        ".env.sample",
        ".env.template",
        ".env.dist",
        ".env.EXAMPLE",
        ".env.defaults",
        "~/.config/gh-cache",
        ".github",
        ".github/workflows",
        ".gitignore",
        ".git/modules",
        "!~/.npmrc",
        "**/*.env",
        "~/.env.d/x",
        ".",
        "${{ github.workspace }}/.npmrc",
        "~",
        "vendor/.env/x",
        "~/.config",
        "dist",
    ];
    for p in no {
        assert_eq!(credential_path(p), None, "{p:?} should not be a credential path");
    }
}

#[test]
fn credential_caches() {
    let cache = |path: &str| {
        format!(
            "on: push\njobs:\n  j:\n    runs-on: ubuntu-latest\n    steps:\n      - uses: actions/cache@v4\n        with:\n          path: {path}\n          key: k\n"
        )
    };
    let cases = [
        ("npmrc", cache("~/.npmrc"), 1),
        ("a list", cache("|\n            ~/.npm\n            ~/.docker/config.json\n            .env"), 2),
        (
            "the git directory with a checkout that persists",
            "on: push\njobs:\n  j:\n    runs-on: ubuntu-latest\n    steps:\n      - uses: actions/checkout@v4\n      - uses: actions/cache@v4\n        with:\n          path: .git\n          key: k\n".to_string(),
            1,
        ),
        (
            "the git directory with a checkout that does not",
            "on: push\njobs:\n  j:\n    runs-on: ubuntu-latest\n    steps:\n      - uses: actions/cache@v4\n        with:\n          path: .git\n          key: k\n      - uses: actions/checkout@v4\n        with:\n          persist-credentials: false\n".to_string(),
            0,
        ),
        ("the git directory without a checkout", cache(".git"), 0),
        ("a directory of the workspace named like one of the home", cache(".docker"), 0),
        ("the ssh directory", cache("~/.ssh"), 1),
        ("a harmless path", cache("~/.npm"), 0),
        ("a cache directory next to credentials of its tool", cache("~/.cargo/registry"), 0),
        (
            "save",
            "on: push\njobs:\n  j:\n    runs-on: ubuntu-latest\n    steps:\n      - uses: actions/cache/save@v4\n        with:\n          path: ~/.config/gh\n          key: k\n".to_string(),
            1,
        ),
        (
            "restore only",
            "on: push\njobs:\n  j:\n    runs-on: ubuntu-latest\n    steps:\n      - uses: actions/cache/restore@v4\n        with:\n          path: ~/.npmrc\n          key: k\n".to_string(),
            0,
        ),
        (
            "another action",
            "on: push\njobs:\n  j:\n    runs-on: ubuntu-latest\n    steps:\n      - uses: actions/upload-artifact@v4\n        with:\n          path: ~/.npmrc\n".to_string(),
            0,
        ),
        ("a pull request workflow too", cache("~/.npmrc").replacen("on: push", "on: pull_request", 1), 1),
        // lookup-only skips the download, not the save of the post step when the key misses
        ("lookup-only", cache("~/.npmrc").replace("key: k\n", "key: k\n          lookup-only: true\n"), 1),
        (
            "lookup-only on save",
            "on: push\njobs:\n  j:\n    runs-on: ubuntu-latest\n    steps:\n      - uses: actions/cache/save@v4\n        with:\n          path: ~/.npmrc\n          key: k\n          lookup-only: true\n".to_string(),
            1,
        ),
        ("cache-mode none", cache("~/.npmrc").replace("jobs:\n", "cache-mode: none\njobs:\n"), 0),
        ("cache-mode read", cache("~/.npmrc").replace("jobs:\n", "cache-mode: read\njobs:\n"), 0),
    ];
    for (name, src, want) in &cases {
        assert_eq!(count(true, src), *want, "pedantic: {name}");
        assert_eq!(count(false, src), 0, "not pedantic: {name}");
    }
}

#[test]
fn credential_cache_message() {
    let src = "on: push\njobs:\n  j:\n    runs-on: ubuntu-latest\n    steps:\n      - uses: actions/cache@v4\n        with:\n          path: ~/.npmrc\n          key: k\n";
    let errs =
        run("profile: correctness\nrules:\n  cache-poisoning:\n    level: error\n    pedantic: true\n", "", parse(src));
    assert_eq!(errs.len(), 1);
    assert_eq!((errs[0].line, errs[0].column), (8, 17));
    assert_eq!(
        errs[0].message,
        "the cache saves \"~/.npmrc\", which can hold credentials (the token of an npm registry). a cache can be restored by other workflows of the repository, so what is in it is not secret. remove the path from the cache, or cache what the step downloads and not the configuration with the token"
    );
}

const PUB: &str =
    "    runs-on: ubuntu-latest\n    permissions:\n      contents: write\n    steps:\n      - run: echo\n";

#[test]
fn job_that_feeds_a_publishing_job() {
    const ON: &str = "on:\n  push:\n    tags: ['v*']\npermissions:\n  contents: read\n";
    const UPLOAD: &str =
        "      - uses: actions/upload-artifact@v4\n        with:\n          name: dist\n          path: dist\n";
    let build = |extra: &str| {
        format!(
            "{ON}jobs:\n  build:\n    runs-on: ubuntu-latest\n    steps:\n      - uses: Swatinem/rust-cache@v2\n{extra}"
        )
    };
    let cases = [
        ("a job that only checks is not a release job", build(""), 0),
        ("uploads and nothing publishes", build(UPLOAD), 0),
        ("a publishing job needs it", format!("{}  publish:\n    needs: build\n{PUB}", build(UPLOAD)), 1),
        (
            "the same without the upload: it only has to pass",
            format!("{}  publish:\n    needs: build\n{PUB}", build("")),
            0,
        ),
        (
            "the id of the job in needs has another case",
            format!("{}  publish:\n    needs: [Build]\n{PUB}", build(UPLOAD)),
            1,
        ),
        (
            "through another job",
            format!(
                "{}  test:\n    needs: build\n    runs-on: ubuntu-latest\n    steps:\n      - run: echo\n  publish:\n    needs: test\n{PUB}",
                build(UPLOAD)
            ),
            1,
        ),
        (
            "a job with an environment",
            format!(
                "{}  deploy:\n    needs: build\n    runs-on: ubuntu-latest\n    environment: production\n    steps:\n      - run: echo\n",
                build(UPLOAD)
            ),
            1,
        ),
        (
            "a job that runs a publishing action",
            format!(
                "{}  release:\n    needs: build\n    runs-on: ubuntu-latest\n    steps:\n      - uses: softprops/action-gh-release@v2\n",
                build(UPLOAD)
            ),
            1,
        ),
        (
            "id-token is how a package is published",
            format!(
                "{}  pypi:\n    needs: build\n    runs-on: ubuntu-latest\n    permissions:\n      id-token: write\n    steps:\n      - run: echo\n",
                build(UPLOAD)
            ),
            1,
        ),
        (
            "a job that comments on the pull request is no publisher",
            format!(
                "{}  note:\n    needs: build\n    runs-on: ubuntu-latest\n    permissions:\n      pull-requests: write\n      issues: write\n    steps:\n      - run: echo\n",
                build(UPLOAD)
            ),
            0,
        ),
        (
            "a job that reads a secret is no publisher",
            format!(
                "{}  notify:\n    needs: build\n    runs-on: ubuntu-latest\n    steps:\n      - run: ./notify\n        env:\n          HOOK: ${{{{ secrets.SLACK_WEBHOOK }}}}\n",
                build(UPLOAD)
            ),
            0,
        ),
        ("a publishing job that does not need it", format!("{}  publish:\n{PUB}", build(UPLOAD)), 0),
        (
            "a job that needs another one",
            format!(
                "{}  other:\n    runs-on: ubuntu-latest\n    steps:\n      - run: echo\n  publish:\n    needs: other\n{PUB}",
                build(UPLOAD)
            ),
            0,
        ),
    ];
    check(&cases, |s| count(false, s));
}

#[test]
fn handoff_follows_the_conditions() {
    const HEAD: &str = "on:\n  push:\n    tags: ['v*']\n  workflow_dispatch:\npermissions:\n  contents: read\n";
    let build = |upload_if: &str| {
        format!(
            "{HEAD}jobs:\n  build:\n    runs-on: ubuntu-latest\n    steps:\n      - uses: Swatinem/rust-cache@v2\n      - uses: actions/upload-artifact@v4\n{upload_if}        with:\n          name: d\n          path: d\n"
        )
    };
    let b = build("");
    let skipped = "  test:\n    needs: build\n    if: github.event_name == 'workflow_dispatch'\n    runs-on: ubuntu-latest\n    steps:\n      - run: echo\n";
    let check_job = "  check:\n    needs: build\n    runs-on: ubuntu-latest\n    steps:\n      - run: echo\n";
    let after = |needs: &str, cond: &str| format!("{b}{skipped}  publish:\n    needs: {needs}\n    if: {cond}\n{PUB}");
    let outside = |cond: &str, pcond: &str| {
        let c = if cond.is_empty() { String::new() } else { format!("    if: {cond}\n") };
        let p = if pcond.is_empty() { String::new() } else { format!("    if: {pcond}\n") };
        format!(
            "{b}  check:\n{c}    runs-on: ubuntu-latest\n    steps:\n      - run: echo\n  publish:\n    needs: [build, check]\n{p}{PUB}"
        )
    };
    let cases = [
        ("both run on tags", format!("{b}  publish:\n    needs: build\n{PUB}"), 1),
        (
            "the publisher only runs on a dispatch",
            format!("{b}  publish:\n    needs: build\n    if: github.event_name == 'workflow_dispatch'\n{PUB}"),
            0,
        ),
        (
            "the publisher runs on tags",
            format!("{b}  publish:\n    needs: build\n    if: startsWith(github.ref, 'refs/tags/')\n{PUB}"),
            1,
        ),
        ("a skipped test, then a release that runs always", after("test", "always()"), 1),
        (
            "a skipped test, then a release without a status function",
            format!("{b}{skipped}  publish:\n    needs: test\n{PUB}"),
            0,
        ),
        (
            "after a skipped test: not cancelled and the test passed",
            after("test", "${{ !cancelled() && needs.test.result == 'success' }}"),
            0,
        ),
        ("after a skipped test: success() is implied", after("test", "github.event_name == 'push'"), 0),
        ("after a skipped test: success() and a push", after("test", "success() && github.event_name == 'push'"), 0),
        ("after a skipped test: not cancelled", after("test", "${{ !cancelled() }}"), 1),
        (
            "after a skipped test and a check that may fail: failure()",
            format!("{b}{skipped}{check_job}  publish:\n    needs: [test, check]\n    if: failure()\n{PUB}"),
            1,
        ),
        (
            "after a skipped test and a check: success only",
            format!("{b}{skipped}{check_job}  publish:\n    needs: [test, check]\n    if: success()\n{PUB}"),
            0,
        ),
        ("after a skipped test: failure()", after("test", "failure()"), 0),
        ("after a skipped test: success() or a push", after("test", "success() || github.event_name == 'push'"), 1),
        ("after a skipped test: always and an unknown variable", after("test", "always() && vars.GO == 'y'"), 1),
        (
            "after a skipped test: the build passed",
            after("[build, test]", "${{ !cancelled() && needs.build.result == 'success' }}"),
            1,
        ),
        (
            "after a skipped test: the build failed",
            after("[build, test]", "${{ needs.build.result == 'failure' && always() }}"),
            1,
        ),
        (
            "after a skipped test: the build was skipped too",
            after("[build, test]", "${{ always() && needs.build.result == 'skipped' }}"),
            0,
        ),
        (
            "outside the chain, skipped on tags: no status function",
            outside("github.event_name == 'workflow_dispatch'", ""),
            0,
        ),
        (
            "outside the chain, skipped on tags: its result is skipped",
            outside("github.event_name == 'workflow_dispatch'", "${{ always() && needs.check.result == 'skipped' }}"),
            1,
        ),
        (
            "outside the chain, skipped on tags: its result is success",
            outside("github.event_name == 'workflow_dispatch'", "${{ always() && needs.check.result == 'success' }}"),
            0,
        ),
        (
            "outside the chain, open: its result is success",
            outside("needs.build.outputs.go == '1'", "${{ always() && needs.check.result == 'success' }}"),
            1,
        ),
        (
            "outside the chain, runs: its result is skipped",
            outside("", "${{ always() && needs.check.result == 'skipped' }}"),
            0,
        ),
        ("outside the chain, runs: no condition", outside("", ""), 1),
        (
            "after a skipped test: a result that no job has",
            after("[build, test]", "${{ always() && needs.build.result == 'neutral' }}"),
            0,
        ),
        (
            "after a skipped test: the result is not success",
            after("test", "${{ always() && needs.test.result != 'success' }}"),
            1,
        ),
        (
            "a job that needs the build and a skipped test",
            format!("{b}{skipped}  publish:\n    needs: [build, test]\n{PUB}"),
            0,
        ),
        (
            "the upload is skipped on tags",
            format!(
                "{}  publish:\n    needs: build\n{PUB}",
                build("        if: github.event_name == 'workflow_dispatch'\n")
            ),
            0,
        ),
    ];
    check(&cases, |s| count(false, s));
}

#[test]
fn dependency_judged_by_its_own_needs() {
    const HEAD: &str = "on:\n  push:\n    tags: ['v*']\n  workflow_dispatch:\npermissions:\n  contents: read\n";
    const BUILD: &str = "jobs:\n  build:\n    runs-on: ubuntu-latest\n    steps:\n      - uses: Swatinem/rust-cache@v2\n      - uses: actions/upload-artifact@v4\n        with:\n          name: d\n          path: d\n";
    let check_job = |cond: &str| {
        let c = if cond.is_empty() { String::new() } else { format!("    if: {cond}\n") };
        format!("  check:\n{c}    runs-on: ubuntu-latest\n    steps:\n      - run: echo\n")
    };
    let cleanup = |cond: &str| {
        format!(
            "  cleanup:\n    needs: check\n    if: {cond}\n    runs-on: ubuntu-latest\n    steps:\n      - run: echo\n"
        )
    };
    let publish = format!(
        "  publish:\n    needs: [build, cleanup]\n    if: ${{{{ always() && needs.cleanup.result == 'success' }}}}\n{PUB}"
    );
    let p = |needs: &str, cond: &str| format!("  publish:\n    needs: [{needs}]\n    if: ${{{{ {cond} }}}}\n{PUB}");
    let open = "github.ref == format('refs/tags/{0}', inputs.t)";
    let cases = [
        ("cleanup runs when the check fails", format!("{}{}{publish}", check_job(""), cleanup("failure()")), 1),
        (
            "cleanup runs when the check does not succeed",
            format!("{}{}{publish}", check_job(""), cleanup("!success()")),
            1,
        ),
        (
            "cleanup after a check that is skipped on tags",
            format!("{}{}{publish}", check_job("github.event_name == 'workflow_dispatch'"), cleanup("failure()")),
            0,
        ),
        (
            "!success() is true when one of them may fail",
            format!("{}{}", check_job(""), p("build, check", "!success()")),
            1,
        ),
        ("one unnamed job cannot fail and be cancelled at once", p("build", "always() && failure() && cancelled()"), 0),
        (
            "two unnamed jobs: one fails and the other is cancelled",
            format!("{}{}", check_job(""), p("build, check", "always() && failure() && cancelled()")),
            1,
        ),
        (
            "success() is true when all succeed",
            format!("{}{}", check_job(""), p("build, check", "success() && github.event_name == 'workflow_dispatch'")),
            0,
        ),
        (
            "a needed job with an open condition may have succeeded",
            format!("{}{}", check_job(open), p("build, check", "always() && needs.check.result == 'success'")),
            1,
        ),
        (
            "a needed job whose condition is true on tags is not skipped",
            format!(
                "{}{}",
                check_job("github.event_name == 'push'"),
                p("build, check", "always() && needs.check.result == 'skipped'")
            ),
            0,
        ),
        (
            "a needed job whose condition is open may be skipped",
            format!("{}{}", check_job(open), p("build, check", "always() && needs.check.result == 'skipped'")),
            1,
        ),
        (
            "cleanup that needs a check that always runs",
            format!("{}{}{publish}", check_job(""), cleanup("success()")),
            1,
        ),
    ];
    let cases: Vec<_> = cases.into_iter().map(|(n, s, w)| (n, format!("{HEAD}{BUILD}{s}"), w)).collect();
    check(&cases, |s| count(false, s));
}

#[test]
fn many_named_results_are_fast() {
    const HEAD: &str = "on:\n  push:\n    tags: ['v*']\n  workflow_dispatch:\npermissions:\n  contents: read\n";
    const BUILD: &str = "jobs:\n  build:\n    runs-on: ubuntu-latest\n    steps:\n      - uses: Swatinem/rust-cache@v2\n      - uses: actions/upload-artifact@v4\n        with:\n          name: d\n          path: d\n";
    let jobs: String = (0..16)
        .map(|i| format!("  c{i}:\n    needs: build\n    runs-on: ubuntu-latest\n    steps:\n      - run: echo\n"))
        .collect();
    let names: Vec<String> = (0..16).map(|i| format!("c{i}")).collect();
    let all: Vec<String> = (0..16).map(|i| format!("needs.c{i}.result == 'success'")).collect();
    let all = all.join(" && ");
    let publish = |cond: &str| {
        format!("{HEAD}{BUILD}{jobs}  publish:\n    needs: [{}]\n    if: ${{{{ {cond} }}}}\n{PUB}", names.join(", "))
    };
    for (cond, want) in [
        (format!("always() && github.event_name == 'workflow_dispatch' && {all}"), 0),
        (format!("always() && github.event_name == 'push' && {all}"), 1),
        (format!("always() && {}", all.replace("'success'", "'neutral'")), 1),
    ] {
        let start = std::time::Instant::now();
        assert_eq!(count(false, &publish(&cond)), want, "{cond}");
        assert!(start.elapsed() < std::time::Duration::from_secs(5), "{cond}");
    }
}

#[test]
fn many_tag_patterns_and_sccache_in_an_action() {
    let src = "on:\n  push:\n    tags: ['a-*', 'b-*', 'c-*', 'd-*', 'e-*', 'f-*', 'g-*', 'h-*', 'i-*', 'v*']\njobs:\n  j:\n    runs-on: ubuntu-latest\n    steps:\n      - uses: Swatinem/rust-cache@v2\n        if: startsWith(github.ref_name, 'v')\n";
    assert_eq!(count(false, src), 1);

    // the variable may come from the workflow that calls the action, which is not known: the finding stays, unless the
    // step of the action switches it off
    let action = |env: &str| {
        format!(
            "name: x\ndescription: d\nruns:\n  using: composite\n  steps:\n    - uses: Mozilla-Actions/sccache-action@v0.0.9\n{env}"
        )
    };
    const CALLER: &str = "on:\n  push:\n    tags: ['v*']\nenv:\n  SCCACHE_GHA_ENABLED: 'true'\njobs:\n  j:\n    runs-on: ubuntu-latest\n    steps:\n      - uses: ./.github/actions/x\n";
    assert_eq!(lint_action(CALLER, &action("")), 1);
    assert_eq!(lint_action(CALLER, &action("      env:\n        SCCACHE_GHA_ENABLED: 'false'\n")), 0);
}

#[test]
fn messages() {
    let src = "on:\n  push:\n    tags: ['v*']\njobs:\n  j:\n    runs-on: ubuntu-latest\n    steps:\n      - uses: Swatinem/rust-cache@v2\n";
    let errs = run(CFG, "", parse(src));
    assert_eq!(errs.len(), 1);
    assert_eq!((errs[0].line, errs[0].column), (8, 15));
    assert_eq!(
        errs[0].message,
        "swatinem/rust-cache restores a cache although the workflow runs on pushed tags, so a poisoned cache entry can end up in the published artifacts. remove this step or set \"lookup-only: true\", or set \"cache-mode: none\" on the job"
    );
    let src = "on: pull_request_target\ncache-mode: write\njobs:\n  j:\n    runs-on: ubuntu-latest\n    cache-mode: write-only\n    steps:\n      - run: echo\n";
    let msgs: Vec<_> = run(CFG, "", parse(src)).into_iter().map(|e| (e.line, e.column, e.message)).collect();
    assert_eq!(
        msgs,
        [
            (2, 13, "\"cache-mode: write\" lets code triggered by \"pull_request_target\" write cache entries that other workflows, including release workflows, restore later. use \"cache-mode: read\" or \"none\"".to_string()),
            (6, 17, "\"cache-mode: write-only\" lets code triggered by \"pull_request_target\" write cache entries that other workflows, including release workflows, restore later. use \"cache-mode: read\" or \"none\"".to_string()),
        ]
    );
}

#[test]
fn publish_commands_and_outputs() {
    let reason = |run: &str| {
        let w = parse(&format!("on: push\njobs:\n  j:\n    runs-on: ubuntu-latest\n    steps:\n      - run: {run}\n"));
        publishing_reason(&flatten_steps(w.jobs.as_ref().unwrap()["j"].steps.as_deref().unwrap()))
    };
    assert_eq!(reason("cargo   publish --locked"), "the job runs \"cargo publish\"");
    assert_eq!(reason("./gradlew build publish"), "the job runs \"gradlew build publish\"");
    assert_eq!(reason("mvn -B deploy"), "the job runs \"mvn -B deploy\"");
    assert_eq!(reason("npm publishx"), "");
    assert_eq!(reason("echo semantic-release"), "the job runs \"semantic-release\"");

    assert!(!build_output_may_change("type=local,dest=${{ runner.temp }}"));
    assert!(build_output_may_change("${{ inputs.out }}"));
    assert!(build_output_may_change("type=${{ inputs.t }}"));
    assert!(build_output_may_change("push=${{ inputs.p }},type=image"));
    assert!(BUILD_OUTPUT_PUSH_RE.is_match("type=image,push-by-digest=true,push=true"));
    assert!(!BUILD_OUTPUT_PUSH_RE.is_match("type=image,push-by-digest=true"));
}
