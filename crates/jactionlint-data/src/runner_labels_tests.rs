use super::compat::*;
use super::*;

// TestRuleRunnerLabelAllGitHubHostedRunnerLabels
#[test]
fn all_github_hosted_runner_labels() {
    let all: Vec<&str> =
        github_hosted_runner_labels().iter().chain(self_hosted_runner_preset_os_labels()).copied().collect();
    assert_eq!(all.len(), default_runner_os_compats().len());
    for l in all {
        assert_eq!(l, l.to_lowercase(), "label {l:?} is not in lower case");
        assert!(default_runner_os_compat(l).is_some(), "{l:?} has no compatibility");
    }
    assert!(default_runner_os_compats().windows(2).all(|w| w[0].0 < w[1].0));
    assert!(default_runner_os_compat("Ubuntu-Latest").is_none(), "the lookup is exact");
}

// TestLatestRunnerLabelsArePinned, for the data: the test of v2 records the last verified mapping, which this one
// repeats, so that a change of the Go table which TestRustData copies here is reviewed here as well.
#[test]
fn latest_runner_labels_are_pinned() {
    for (label, want) in [
        ("ubuntu-latest", UBUNTU_2404 | UBUNTU_2604),
        ("ubuntu-latest-4-cores", UBUNTU_2404 | UBUNTU_2604),
        ("ubuntu-latest-8-cores", UBUNTU_2404 | UBUNTU_2604),
        ("ubuntu-latest-16-cores", UBUNTU_2404 | UBUNTU_2604),
        ("windows-latest", WINDOWS_2025),
        ("windows-latest-8-cores", WINDOWS_2025),
        ("windows-2025", WINDOWS_2025),
        ("windows-2025-vs2026", WINDOWS_2025),
        ("macos-latest", MACOS_26),
        ("macos-latest-large", MACOS_26_LARGE),
        ("macos-latest-xlarge", MACOS_26_XLARGE),
        ("windows-11-arm", WINDOWS_11_ARM),
        ("windows-11-vs2026-arm", WINDOWS_11_VS2026_ARM),
    ] {
        assert_eq!(default_runner_os_compat(label), Some(want), "{label}");
    }
    for (os, want) in [("ubuntu", "ubuntu-24.04"), ("windows", "windows-2025"), ("macos", "macos-26")] {
        let img = latest_runner_image(os).unwrap();
        assert_eq!(img.pin, want, "{os}");
        let latest = default_runner_os_compat(&format!("{os}-latest")).unwrap();
        assert_ne!(
            default_runner_os_compat(img.pin).unwrap() & latest,
            0,
            "{os}: the pin is not an image of the label"
        );
    }
    assert!(!latest_runner_image("ubuntu").unwrap().rollout.is_empty());
    assert!(latest_runner_image("windows").unwrap().rollout.is_empty());
    assert!(latest_runner_image("macos").unwrap().rollout.is_empty());
}

// TestRunnerProvidersTable
#[test]
fn runner_providers_table() {
    let mut seen = std::collections::HashSet::new();
    for p in runner_providers() {
        assert!(p.name == p.name.to_lowercase() && seen.insert(p.name) && p.docs.starts_with("https://"), "{}", p.name);
        assert!(!p.exact.is_empty() || !p.prefixes.is_empty(), "provider {:?} has no label", p.name);
        for s in p.exact.iter().chain(p.prefixes) {
            assert_eq!(*s, s.to_lowercase(), "provider {:?}: {s:?} must be in lower case", p.name);
            // A provider must never swallow a label of GitHub, which is checked before it
            assert!(default_runner_os_compat(s).is_none(), "provider {:?}: {s:?} is a label of GitHub", p.name);
            for gh in github_hosted_runner_labels() {
                assert!(
                    !gh.starts_with(s),
                    "provider {:?}: the prefix {s:?} covers the label {gh:?} of GitHub",
                    p.name
                );
            }
        }
    }
}

// The labels of TestRunnerProviderLabels and TestRunnerProviderLabelsNotAccepted
#[test]
fn runner_provider_labels() {
    for label in [
        "blacksmith-4vcpu-ubuntu-2404",
        "blacksmith-2vcpu-ubuntu-2204-arm",
        "blacksmith-6vcpu-macos-latest",
        "blacksmith-2vcpu-windows-2025",
        "depot-ubuntu-24.04",
        "depot-ubuntu-24.04-arm-8",
        "depot-ubuntu-latest",
        "depot-windows-2022-4",
        "depot-macos-26",
        "ubicloud",
        "ubicloud-arm",
        "ubicloud-standard-2",
        "ubicloud-standard-4-arm-ubuntu-2204",
        "ubicloud-premium-8",
        "ubicloud-premium-16-arm-ubuntu-2404",
        "warp-ubuntu-latest-x64-4x",
        "warp-ubuntu-2404-arm64-8x",
        "warp-macos-26-arm64-6x",
        "warp-windows-2025-vs2026-x64-32x",
        "namespace-profile-big-apple",
        "nscloud-ubuntu-22.04-amd64-8x16-with-cache",
        "namespace-features:container.privileged=true",
        "runner=64cpu-linux-x64",
        "family=m8+c8",
        "image=ubuntu24-full-x64",
        "cpu=2+8",
        "ram=16+64",
        "spot=false",
        "extras=s3-cache",
        "runs-on=12345/runner=2cpu-linux-x64",
        "Blacksmith-4vcpu-Ubuntu-2404",
    ] {
        assert!(runner_provider_of::<&str>(label, None).is_some(), "{label} is not a label of a provider");
    }
    for label in [
        "buildjet-2vcpu-ubuntu-2204",
        "blacksmith",
        "blacksmith-",
        "depot-",
        "depot-gpu",
        "warp",
        "warp-",
        "ubicloud-gpu",
        "ubicloud-premium-",
        "ubicloud-premium",
        "ubicloud-",
        "namespace",
        "namespace-profile-",
        "ubunt-latest",
        "ubuntu-24.4",
        "linux-latest",
        "gpu",
        "runner",
        "runs-on",
        "cpu",
        "image=",
        "macos-latest-blacksmith",
        "xblacksmith-4vcpu",
    ] {
        assert_eq!(runner_provider_of::<&str>(label, None), None, "{label}");
    }
}

// The provider part of TestRunnerProvidersOption
#[test]
fn runner_providers_option() {
    const BS: &str = "blacksmith-4vcpu-ubuntu-2404";
    assert_eq!(runner_provider_of::<&str>(BS, None), Some("blacksmith"));
    assert_eq!(runner_provider_of(BS, Some(&["blacksmith"])), Some("blacksmith"));
    assert_eq!(runner_provider_of(BS, Some(&["Blacksmith"])), Some("blacksmith"));
    assert_eq!(runner_provider_of(BS, Some(&["depot"])), None);
    assert_eq!(runner_provider_of("depot-ubuntu-24.04", Some(&["depot", "blacksmith"])), Some("depot"));
    assert_eq!(runner_provider_of::<&str>(BS, Some(&[])), None);

    assert_eq!(validate_runner_providers(&["Depot", "warpbuild"]), Ok(()));
    let err = validate_runner_providers(&["blacksmth"]).unwrap_err();
    assert_eq!(
        err,
        "unknown provider \"blacksmth\" in \"self-hosted-runner.providers\". available providers are \"blacksmith\", \
         \"depot\", \"namespace\", \"runson\", \"ubicloud\", \"warpbuild\""
    );
}

// TestRunnerLabelRetirementTable
#[test]
fn runner_label_retirement_table() {
    let mut seen = std::collections::HashSet::new();
    for r in runner_label_retirements() {
        assert!(
            r.label == r.label.to_lowercase() && seen.insert(r.label),
            "{:?} must be unique and in lower case",
            r.label
        );
        let retired = r.retired_on(); // panics on a malformed date
        if !r.deprecated.is_empty() {
            let deprecated = Day::parse(r.deprecated).expect("a valid date");
            assert!(
                deprecated < retired,
                "{}: deprecated on {} is not before retired on {}",
                r.label,
                r.deprecated,
                r.retired
            );
        }
        assert!(
            !r.use_instead.is_empty() && r.source.starts_with("https://github.com/actions/runner-images/issues/"),
            "{}: needs successors and the announcement",
            r.label
        );
        for u in r.use_instead {
            assert!(default_runner_os_compat(u).is_some(), "{}: the successor {u:?} is not a known label", r.label);
            assert!(
                runner_label_retirement_of(u).is_none(),
                "{}: the successor {u:?} is retired or deprecated too",
                r.label
            );
        }
        assert_eq!(
            default_runner_os_compat(r.label).is_some(),
            !r.deprecated.is_empty(),
            "{}: it is in the table of labels exactly while it is deprecated, not yet retired",
            r.label
        );
    }
}

#[test]
fn retirement_of_a_label() {
    let r = runner_label_retirement_of("Ubuntu-20.04").unwrap();
    assert_eq!(r.label, "ubuntu-20.04");
    assert_eq!(r.use_text(), "\"ubuntu-24.04\" or \"ubuntu-26.04\"");
    let day = |s| Day::parse(s).unwrap();
    assert!(!r.is_retired(day("2025-04-14")));
    assert!(r.is_retired(day("2025-04-15")), "the day of the retirement counts");
    assert!(r.is_retired(day("2026-01-01")));
    assert!(runner_label_retirement_of("ubuntu-24.04").is_none());
}

#[test]
fn days() {
    assert_eq!(Day::parse("2024-02-29"), Some(Day { year: 2024, month: 2, day: 29 }));
    for bad in ["2025-02-29", "2025-13-01", "2025-00-10", "2025-04-31", "2025-4-01", "2025/04/01", "+025-04-01", ""] {
        assert_eq!(Day::parse(bad), None, "{bad}");
    }
    assert_eq!(Day::from_unix_seconds(0), Day { year: 1970, month: 1, day: 1 });
    assert_eq!(Day::from_unix_seconds(1_735_689_599), Day { year: 2024, month: 12, day: 31 });
    assert_eq!(Day::from_unix_seconds(1_735_689_600), Day { year: 2025, month: 1, day: 1 });
    assert_eq!(Day::from_unix_seconds(951_782_400), Day { year: 2000, month: 2, day: 29 });
    assert_eq!(Day::from_unix_seconds(-1), Day { year: 1969, month: 12, day: 31 });
    let t = UNIX_EPOCH - std::time::Duration::from_millis(1);
    assert_eq!(Day::of(t), Day { year: 1969, month: 12, day: 31 });
}
