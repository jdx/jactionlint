//! The tests of uses_test.go.

use super::*;

#[test]
fn canon_local_uses_spec_forms() {
    for (spec, want) in [
        ("./action", Some("./action")),
        ("./.github/actions/my-action", Some("./.github/actions/my-action")),
        ("./.github/workflows/ci.yml", Some("./.github/workflows/ci.yml")),
        ("$/action", Some("./action")),
        ("$/.github/actions/my-action", Some("./.github/actions/my-action")),
        ("$/.github/workflows/ci.yml", Some("./.github/workflows/ci.yml")),
        ("$/", Some("./")),
        ("owner/repo@v1", None),
        ("owner/repo/path@v1", None),
        ("docker://alpine:3.18", None),
        ("$action", None),
        ("$", None),
        ("../action", None),
        ("", None),
    ] {
        assert_eq!(canon_local_uses_spec(spec).as_deref(), want, "{spec:?}");
    }
    for path in ["action", ".github/actions/my-action", ".github/workflows/ci.yml"] {
        assert_eq!(canon_local_uses_spec(&format!("./{path}")), canon_local_uses_spec(&format!("$/{path}")));
    }
}

fn want(kind: UsesKind, f: impl FnOnce(&mut UsesRef)) -> UsesRef {
    let mut u = UsesRef { kind, ..Default::default() };
    f(&mut u);
    u
}

#[test]
fn parse_uses() {
    let sha = "0123456789abcdef0123456789abcdef01234567";
    let digest = format!("sha256:{}", "ab".repeat(32));
    let upper_digest = format!("SHA256:{}", "AB".repeat(32));
    let repo = |o: &str, r: &str, sub: &str, rf: &str, k: RefKind| {
        let (o, r, sub, rf) = (o.to_string(), r.to_string(), sub.to_string(), rf.to_string());
        move |u: &mut UsesRef| {
            u.owner = o;
            u.repo = r;
            u.subpath = sub;
            u.reference = rf;
            u.has_ref = true;
            u.ref_kind = k;
        }
    };
    use RefKind::*;
    use UsesKind::*;
    let cases: Vec<(String, UsesRef)> = vec![
        ("actions/checkout@v4".into(), want(Action, repo("actions", "checkout", "", "v4", SemverTag))),
        (format!("actions/checkout@{sha}"), want(Action, repo("actions", "checkout", "", sha, FullSha))),
        (
            format!("actions/checkout@{sha}{}", &sha[..24]),
            want(Action, repo("actions", "checkout", "", &format!("{sha}{}", &sha[..24]), FullSha)),
        ),
        (format!("actions/checkout@{sha}0"), want(Action, repo("actions", "checkout", "", &format!("{sha}0"), Other))),
        (format!("a/b@{}", sha.to_uppercase()), want(Action, repo("a", "b", "", &sha.to_uppercase(), FullSha))),
        ("a/b@abc1234".into(), want(Action, repo("a", "b", "", "abc1234", ShortSha))),
        (format!("a/b@{}", &sha[..39]), want(Action, repo("a", "b", "", &sha[..39], ShortSha))),
        ("a/b@abc123".into(), want(Action, repo("a", "b", "", "abc123", Other))),
        ("a/b@main".into(), want(Action, repo("a", "b", "", "main", Other))),
        ("a/b@release/v1".into(), want(Action, repo("a", "b", "", "release/v1", Other))),
        ("a/b@v1.2.3".into(), want(Action, repo("a", "b", "", "v1.2.3", SemverTag))),
        ("a/b@1.2.3-rc.1".into(), want(Action, repo("a", "b", "", "1.2.3-rc.1", SemverTag))),
        ("github/codeql-action/init@v3".into(), want(Action, repo("github", "codeql-action", "init", "v3", SemverTag))),
        ("a/b/c/d@v1".into(), want(Action, repo("a", "b", "c/d", "v1", SemverTag))),
        ("a/b/@v1".into(), want(Action, repo("a", "b", "", "v1", SemverTag))),
        ("a/b/c/@v1".into(), want(Action, repo("a", "b", "c/", "v1", SemverTag))),
        ("Actions/Checkout@v4".into(), want(Action, repo("Actions", "Checkout", "", "v4", SemverTag))),
        ("a/b@v1@v2".into(), want(Action, repo("a", "b", "", "v1@v2", Other))),
        (
            "o/r/.github/workflows/x.yml@v1".into(),
            want(ReusableWorkflow, repo("o", "r", ".github/workflows/x.yml", "v1", SemverTag)),
        ),
        (
            format!("o/r/.github/workflows/X.YAML@{sha}"),
            want(ReusableWorkflow, repo("o", "r", ".github/workflows/X.YAML", sha, FullSha)),
        ),
        (
            "actions/checkout".into(),
            want(Invalid, |u| {
                u.problem = "ref is missing";
                u.owner = "actions".into();
                u.repo = "checkout".into();
            }),
        ),
        (
            "checkout@v4".into(),
            want(Invalid, |u| {
                u.problem = "owner is missing";
                u.reference = "v4".into();
                u.has_ref = true;
                u.ref_kind = SemverTag;
            }),
        ),
        (
            "a/b@".into(),
            want(Invalid, |u| {
                repo("a", "b", "", "", Other)(u);
                u.problem = USES_PROBLEM_EMPTY_PART;
            }),
        ),
        (
            "/b@v1".into(),
            want(Invalid, |u| {
                repo("", "b", "", "v1", SemverTag)(u);
                u.problem = USES_PROBLEM_EMPTY_PART;
            }),
        ),
        (
            "a/@v1".into(),
            want(Invalid, |u| {
                repo("a", "", "", "v1", SemverTag)(u);
                u.problem = USES_PROBLEM_EMPTY_PART;
            }),
        ),
        ("".into(), want(Invalid, |u| u.problem = "ref is missing")),
        (
            "@".into(),
            want(Invalid, |u| {
                u.problem = "owner is missing";
                u.has_ref = true;
                u.ref_kind = Other;
            }),
        ),
        (
            "a/b@${{ inputs.ref }}".into(),
            want(Action, |u| {
                repo("a", "b", "", "${{ inputs.ref }}", Other)(u);
                u.dynamic = true;
            }),
        ),
        (
            "${{ env.O }}/b@v1".into(),
            want(Action, |u| {
                repo("${{ env.O }}", "b", "", "v1", Other)(u);
                u.dynamic = true;
            }),
        ),
        ("./.github/actions/x".into(), want(Local, |u| u.path = "./.github/actions/x".into())),
        ("$/.github/actions/x".into(), want(Local, |u| u.path = "./.github/actions/x".into())),
        ("./x@v1".into(), want(Local, |u| u.path = "./x@v1".into())),
        (
            "docker://alpine:3.18".into(),
            want(Docker, |u| {
                u.image = "alpine".into();
                u.tag = "3.18".into();
                u.has_tag = true;
            }),
        ),
        ("docker://alpine".into(), want(Docker, |u| u.image = "alpine".into())),
        (
            "docker://alpine:".into(),
            want(Docker, |u| {
                u.image = "alpine".into();
                u.has_tag = true;
            }),
        ),
        (
            format!("docker://alpine@{digest}"),
            want(Docker, |u| {
                u.image = "alpine".into();
                u.digest = digest.clone();
                u.ref_kind = Digest;
            }),
        ),
        (
            format!("docker://alpine:3.18@{digest}"),
            want(Docker, |u| {
                u.image = "alpine".into();
                u.tag = "3.18".into();
                u.has_tag = true;
                u.digest = digest.clone();
                u.ref_kind = Digest;
            }),
        ),
        (
            format!("docker://host:5000/img@{digest}"),
            want(Docker, |u| {
                u.image = "host:5000/img".into();
                u.digest = digest.clone();
                u.ref_kind = Digest;
            }),
        ),
        (
            "docker://host:5000/img:v1".into(),
            want(Docker, |u| {
                u.image = "host:5000/img".into();
                u.tag = "v1".into();
                u.has_tag = true;
            }),
        ),
        ("docker://host:5000/img".into(), want(Docker, |u| u.image = "host:5000/img".into())),
        (
            "docker://alpine@sha256:abc".into(),
            want(Docker, |u| {
                u.image = "alpine".into();
                u.digest = "sha256:abc".into();
            }),
        ),
        (
            format!("docker://alpine@{upper_digest}"),
            want(Docker, |u| {
                u.image = "alpine".into();
                u.digest = upper_digest.clone();
                u.ref_kind = Digest;
            }),
        ),
        ("docker://".into(), want(Invalid, |u| u.problem = "image is missing")),
    ];
    for (spec, mut want) in cases {
        want.raw = spec.clone();
        assert_eq!(UsesRef::parse(&spec), want, "{spec:?}");
    }
}

#[test]
fn uses_ref_helpers() {
    let sha = "a".repeat(40);
    let digest = format!("@sha256:{}", "0".repeat(64));
    for (spec, want) in [
        (format!("a/b@{sha}"), true),
        (format!("a/b/c@{sha}"), true),
        (format!("a/b/.github/workflows/x.yml@{sha}"), true),
        ("a/b@v1".into(), false),
        ("a/b@main".into(), false),
        ("a/b@abc1234".into(), false),
        ("a/b".into(), false),
        ("a/b@${{ inputs.sha }}".into(), false),
        ("./x".into(), true),
        ("$/x".into(), true),
        (format!("docker://alpine{digest}"), true),
        (format!("docker://host:5000/img{digest}"), true),
        ("docker://alpine:3".into(), false),
        ("docker://alpine:3@sha256:abc".into(), false),
        ("".into(), false),
    ] {
        assert_eq!(UsesRef::parse(&spec).is_pinned(), want, "{spec:?}");
    }
    for (spec, want) in [
        ("actions/checkout@v4", "actions/checkout"),
        ("Actions/Checkout@v4", "actions/checkout"),
        ("github/codeql-action/init@v3", "github/codeql-action/init"),
        ("github/codeql-action/init/@v3", "github/codeql-action/init"),
        ("a/b/.github/workflows/X.yml@v1", "a/b/.github/workflows/X.yml"),
        ("a/b/@v1", "a/b"),
        ("$/x", "./x"),
        ("./x", "./x"),
        ("docker://host:5000/img:v1", "host:5000/img"),
        ("nope", ""),
    ] {
        assert_eq!(UsesRef::parse(spec).canonical_name(), want, "{spec:?}");
    }
    for (a, b, want) in [
        ("actions/checkout@v4", "actions/checkout/sub@v3", true),
        ("Actions/Checkout@v4", "actions/checkout@v4", true),
        ("o/r/.github/workflows/x.yml@v1", "o/r@v1", true),
        ("o/r@v1", "o/other@v1", false),
        ("o/r@v1", "p/r@v1", false),
        ("o/r@v1", "./x", false),
        ("./x", "./x", false),
        ("docker://o/r", "docker://o/r", false),
        ("o/r", "o/r@v1", false),
    ] {
        assert_eq!(UsesRef::parse(a).same_repo(Some(&UsesRef::parse(b))), want, "{a:?} {b:?}");
    }
    assert!(!UsesRef::parse("o/r@v1").same_repo(None));
}

#[test]
fn kind_strings() {
    for k in [UsesKind::Invalid, UsesKind::Action, UsesKind::ReusableWorkflow, UsesKind::Docker, UsesKind::Local] {
        assert!(!k.to_string().is_empty());
    }
    for k in [RefKind::None, RefKind::FullSha, RefKind::ShortSha, RefKind::SemverTag, RefKind::Other, RefKind::Digest] {
        assert!(!k.to_string().is_empty());
    }
}

#[test]
fn workflow_call_uses_formats() {
    for (spec, local, repo) in [
        ("./.github/workflows/x.yml", true, false),
        ("$/.github/workflows/x.yml", true, false),
        ("./", false, false),
        ("./x.yml@v1", false, false),
        ("o/r/.github/workflows/x.yml@v1", false, true),
        ("o/r/x.yml@v1", false, true),
        ("o/r/x@v1", false, true),
        ("o/r@v1", false, false),
        ("o/r/@v1", false, false),
        ("o/r/x@", false, false),
        ("/r/x@v1", false, false),
        ("o//x@v1", false, false),
        (".o/r/x@v1", false, false),
        ("docker://o/r/x@v1", false, false),
    ] {
        let u = UsesRef::parse(spec);
        assert_eq!((u.is_local_workflow_call(), u.is_repo_workflow_call()), (local, repo), "{spec:?}");
    }
}

#[test]
fn self_repository_problems() {
    assert_eq!(self_repository_problem("./x"), "");
    assert_eq!(self_repository_problem("$/x"), "");
    assert!(self_repository_problem("$/x@v1").contains("has an \"@ref\" suffix"));
    assert!(self_repository_problem("$/../x").contains("leaves the repository"));
    assert!(self_repository_problem("$/a/../../x").contains("leaves the repository"));
}

#[test]
fn semver_tags() {
    for (s, want) in [
        ("v1", true),
        ("1", true),
        ("v1.2", true),
        ("v1.2.3", true),
        ("v1.2.3.4", false),
        ("1.2.3-rc.1", true),
        ("1.2.3+build", true),
        ("1.2-", false),
        ("v", false),
        ("V1", false),
        ("v1.", false),
        ("v1.x", false),
    ] {
        assert_eq!(is_semver_tag(s), want, "{s:?}");
    }
}
