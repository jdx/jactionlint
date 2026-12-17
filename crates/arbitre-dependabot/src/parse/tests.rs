use std::path::PathBuf;

use super::*;

fn testdata() -> PathBuf {
    PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("../../testdata")
}

fn parse_file(rel: &str) -> Dependabot {
    let src = std::fs::read_to_string(testdata().join(rel)).unwrap();
    let (d, errs) = parse_dependabot(&src);
    assert!(errs.is_empty(), "{errs:?}");
    d.unwrap()
}

fn vals(v: &Option<Vec<Str>>) -> Vec<&str> {
    v.iter().flatten().map(|s| s.value.as_str()).collect()
}

/// `TestParseDependabotTree`.
#[test]
fn tree() {
    let d = parse_file("ok/dependabot_full.yaml");
    let v = d.version.as_ref().unwrap();
    assert_eq!((v.value, v.pos), (2, Pos::new(1, 10)));
    assert!(d.enable_beta_ecosystems.as_ref().unwrap().value);
    assert_eq!(d.registries.len(), 2);
    let r = &d.registries[0];
    assert_eq!((r.name.value.as_str(), r.type_.as_ref().unwrap().value.as_str()), ("npm-github", "npm-registry"));
    assert!(r.replaces_base.as_ref().unwrap().value);
    assert_eq!(r.pos, Pos::new(4, 3));
    let s = &d.registries[1].settings;
    assert_eq!((s.len(), s[0].key.value.as_str(), s[0].value.value.as_str()), (2, "tenant-id", "1234"));
    assert_eq!(d.updates().len(), 3);

    let u = &d.updates()[0];
    let e = u.package_ecosystem.as_ref().unwrap();
    assert_eq!((e.value.as_str(), u.pos, e.pos), ("npm", Pos::new(15, 5), Pos::new(15, 24)));
    let sc = u.schedule.as_ref().unwrap();
    let get = |s: &Option<Str>| s.as_ref().unwrap().value.clone();
    assert_eq!(
        (get(&sc.interval), get(&sc.day), get(&sc.time), get(&sc.timezone), sc.pos),
        ("weekly".into(), "monday".into(), "09:30".into(), "Asia/Tokyo".into(), Pos::new(17, 5))
    );
    assert_eq!(u.labels.as_deref().map(<[Str]>::len), Some(0), "empty labels must be kept as an empty list");
    assert_eq!(u.open_pull_requests_limit.as_ref().unwrap().value, 10);
    assert_eq!(u.milestone.as_ref().unwrap().value, 4);
    assert!(!u.vendor.as_ref().unwrap().value);
    let c = u.cooldown.as_ref().unwrap();
    let days = |i: &Option<Int>| i.as_ref().unwrap().value;
    assert_eq!(
        (days(&c.default_days), days(&c.semver_major_days), days(&c.semver_minor_days), days(&c.semver_patch_days)),
        (7, 30, 14, 3)
    );
    assert_eq!((vals(&c.include), vals(&c.exclude)), (vec!["*"], vec!["lodash"]));
    let a = u.allow.as_ref().unwrap();
    assert_eq!(
        (a.len(), get(&a[0].dependency_type), get(&a[1].dependency_name)),
        (2, "direct".into(), "react*".into())
    );
    let i = u.ignore();
    assert_eq!((i.len(), vals(&i[0].versions).len(), vals(&i[0].update_types).len()), (1, 2, 1));
    let g = &u.groups;
    assert_eq!(
        (g.len(), g[0].name.value.as_str(), vals(&g[0].update_types).len(), get(&g[1].group_by)),
        (2, "production", 2, "dependency-name".into())
    );
    let cm = u.commit_message.as_ref().unwrap();
    assert_eq!((get(&cm.prefix), get(&cm.include)), ("deps".into(), "scope".into()));
    assert_eq!(get(&u.pull_request_branch_name.as_ref().unwrap().separator), "-");

    let m = &d.updates()[1];
    assert_eq!(m.directories().len(), 2);
    assert!(m.directory.is_none());
    assert_eq!(get(&m.schedule.as_ref().unwrap().cronjob), "0 9 * * 1");
    assert_eq!(vals(&m.registries), vec!["*"]);
}

/// `TestParseDependabotMultiEcosystemGroups`.
#[test]
fn multi_ecosystem_groups() {
    let d = parse_file("ok/dependabot_multi_ecosystem.yaml");
    assert_eq!(d.multi_ecosystem_groups.len(), 1);
    let g = &d.multi_ecosystem_groups[0];
    assert_eq!(g.name.value, "infra");
    assert_eq!(g.schedule.as_ref().unwrap().interval.as_ref().unwrap().value, "weekly");
    assert_eq!(vals(&g.labels).len(), 1);
    assert_eq!(g.commit_message.as_ref().unwrap().prefix.as_ref().unwrap().value, "chore");
    let u = &d.updates()[0];
    assert_eq!(u.multi_ecosystem_group.as_ref().unwrap().value, "infra");
    assert_eq!(vals(&u.patterns).len(), 1);
    assert!(u.schedule.is_none());
}

/// `TestParseDependabotDoesNotPanic`: truncated and broken inputs.
#[test]
fn does_not_panic() {
    for dir in ["ok", "err", "examples"] {
        for e in std::fs::read_dir(testdata().join(dir)).unwrap() {
            let p = e.unwrap().path();
            let n = p.file_name().unwrap().to_string_lossy().to_string();
            if !n.starts_with("dependabot_") || !n.ends_with(".yaml") {
                continue;
            }
            let src = std::fs::read(&p).unwrap();
            for i in 0..=src.len() {
                if let Ok(s) = std::str::from_utf8(&src[..i]) {
                    parse_dependabot(s);
                }
            }
        }
    }
    for s in [
        "",
        "~",
        "[]",
        "- a",
        "version: &a 2\nupdates: *a",
        "updates: &u\n  - *u",
        "version: 2\nupdates:\n  - &x {package-ecosystem: npm}\n  - *x",
        "version: 2\nupdates: [~]",
        "version: 2\nregistries: {a: ~}\nupdates: [{package-ecosystem: npm, directory: /, schedule: {interval: daily}, registries: [~, []]}]",
        "version: 2\nupdates:\n  - <<: {a: b}",
    ] {
        parse_dependabot(s);
    }
}

#[test]
fn misspellings() {
    for (got, want, is) in [
        ("intervall", "interval", true),
        ("Interval", "interval", true),
        ("word-separator", "separator", true),
        ("separator_char", "separator", true),
        ("package_ecosystem", "package-ecosystem", true),
        ("package-ecosytem", "package-ecosystem", true),
        ("day", "interval", false),
        ("dayy", "interval", false),
        ("time", "timezone", false),
    ] {
        assert_eq!(is_misspelling(got, want), is, "{got:?} for {want:?}");
    }
}

#[test]
fn time_of_day() {
    for (s, want) in [
        ("09:30", true),
        ("23:59", true),
        ("00:00", true),
        ("24:00", false),
        ("9:30", false),
        ("09:60", false),
        ("0930", false),
    ] {
        assert_eq!(is_time_of_day(s), want, "{s:?}");
    }
}

#[test]
fn empty_and_not_yaml() {
    let (d, errs) = parse_dependabot("");
    assert!(d.is_some());
    assert_eq!(errs.len(), 1);
    assert_eq!(
        (errs[0].id.as_str(), errs[0].message.as_str(), errs[0].line, errs[0].column),
        ("dependabot-syntax", "Dependabot configuration is empty", 1, 1)
    );
    let (d, errs) = parse_dependabot("version: [\n");
    assert!(d.is_none());
    assert!(
        errs.len() == 1 && errs[0].id == "yaml-syntax" && errs[0].message.starts_with("could not parse as YAML: "),
        "{errs:?}"
    );
}
