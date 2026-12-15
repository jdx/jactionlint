// The labels of runners, their providers and their retirements. Edited by hand: v2 wrote these tables by hand in Go
// (rule_runner_label.go, runner_label_providers.go and runner_label_retirement.go), and the Go code is gone.

use crate::runner_labels::{LatestRunnerImage, RunnerLabelRetirement, RunnerOsCompat, RunnerProvider};
use bits::*;

/// The bits of `runnerOSCompat`, with the values of v2.
pub(crate) mod bits {
    use super::RunnerOsCompat;

    pub const UBUNTU_2204: RunnerOsCompat = 2;
    pub const UBUNTU_2404: RunnerOsCompat = 4;
    pub const UBUNTU_2604: RunnerOsCompat = 8;
    pub const MACOS_14: RunnerOsCompat = 16;
    pub const MACOS_14_LARGE: RunnerOsCompat = 32;
    pub const MACOS_14_XLARGE: RunnerOsCompat = 64;
    pub const MACOS_15: RunnerOsCompat = 128;
    pub const MACOS_15_INTEL: RunnerOsCompat = 256;
    pub const MACOS_15_LARGE: RunnerOsCompat = 512;
    pub const MACOS_15_XLARGE: RunnerOsCompat = 1024;
    pub const MACOS_26: RunnerOsCompat = 2048;
    pub const MACOS_26_INTEL: RunnerOsCompat = 4096;
    pub const MACOS_26_LARGE: RunnerOsCompat = 8192;
    pub const MACOS_26_XLARGE: RunnerOsCompat = 16384;
    pub const XCODE_27: RunnerOsCompat = 32768;
    pub const XCODE_27_XLARGE: RunnerOsCompat = 65536;
    pub const WINDOWS_2022: RunnerOsCompat = 131072;
    pub const WINDOWS_2025: RunnerOsCompat = 262144;
    pub const WINDOWS_11_ARM: RunnerOsCompat = 524288;
    pub const WINDOWS_11_VS2026_ARM: RunnerOsCompat = 1048576;
}

/// Where the moving "-latest" labels point (`compatUbuntuLatest` and the like).
pub(crate) mod latest {
    use super::RunnerOsCompat;
    use super::bits::*;

    pub const UBUNTU_LATEST: RunnerOsCompat = UBUNTU_2404 | UBUNTU_2604;
    pub const WINDOWS_LATEST: RunnerOsCompat = WINDOWS_2025;
    pub const MACOS_LATEST: RunnerOsCompat = MACOS_26;
    pub const MACOS_LATEST_LARGE: RunnerOsCompat = MACOS_26_LARGE;
    pub const MACOS_LATEST_XLARGE: RunnerOsCompat = MACOS_26_XLARGE;
}

/// `allGitHubHostedRunnerLabels`, in the order of v2.
pub(crate) static GITHUB_HOSTED_RUNNER_LABELS: &[&str] = &["windows-latest", "windows-latest-8-cores", "windows-2025", "windows-2025-vs2026", "windows-2022", "windows-11-arm", "windows-11-vs2026-arm", "ubuntu-slim", "ubuntu-latest", "ubuntu-latest-4-cores", "ubuntu-latest-8-cores", "ubuntu-latest-16-cores", "ubuntu-26.04", "ubuntu-26.04-arm", "ubuntu-24.04", "ubuntu-24.04-arm", "ubuntu-22.04", "ubuntu-22.04-arm", "macos-latest", "macos-latest-xlarge", "macos-latest-large", "macos-26-intel", "macos-26-xlarge", "macos-26-large", "macos-26", "macos-15-intel", "macos-15-xlarge", "macos-15-large", "macos-15", "macos-14-xlarge", "macos-14-large", "macos-14", "xcode-27", "xcode-27-xlarge"];

/// `selfHostedRunnerPresetOSLabels`.
pub(crate) static SELF_HOSTED_RUNNER_PRESET_OS_LABELS: &[&str] = &["linux", "macos", "windows"];

/// `selfHostedRunnerPresetOtherLabels`.
pub(crate) static SELF_HOSTED_RUNNER_PRESET_OTHER_LABELS: &[&str] = &["self-hosted", "x64", "arm", "arm64"];

/// `defaultRunnerOSCompats`, sorted by label.
pub(crate) static DEFAULT_RUNNER_OS_COMPATS: &[(&str, RunnerOsCompat)] = &[
    ("linux", UBUNTU_2204 | UBUNTU_2404 | UBUNTU_2604),
    ("macos", MACOS_14 | MACOS_14_LARGE | MACOS_14_XLARGE | MACOS_15 | MACOS_15_INTEL | MACOS_15_LARGE | MACOS_15_XLARGE | MACOS_26 | MACOS_26_INTEL | MACOS_26_LARGE | MACOS_26_XLARGE | XCODE_27 | XCODE_27_XLARGE),
    ("macos-14", MACOS_14),
    ("macos-14-large", MACOS_14_LARGE),
    ("macos-14-xlarge", MACOS_14_XLARGE),
    ("macos-15", MACOS_15),
    ("macos-15-intel", MACOS_15_INTEL),
    ("macos-15-large", MACOS_15_LARGE),
    ("macos-15-xlarge", MACOS_15_XLARGE),
    ("macos-26", MACOS_26),
    ("macos-26-intel", MACOS_26_INTEL),
    ("macos-26-large", MACOS_26_LARGE),
    ("macos-26-xlarge", MACOS_26_XLARGE),
    ("macos-latest", MACOS_26),
    ("macos-latest-large", MACOS_26_LARGE),
    ("macos-latest-xlarge", MACOS_26_XLARGE),
    ("ubuntu-22.04", UBUNTU_2204),
    ("ubuntu-22.04-arm", UBUNTU_2204),
    ("ubuntu-24.04", UBUNTU_2404),
    ("ubuntu-24.04-arm", UBUNTU_2404),
    ("ubuntu-26.04", UBUNTU_2604),
    ("ubuntu-26.04-arm", UBUNTU_2604),
    ("ubuntu-latest", UBUNTU_2404 | UBUNTU_2604),
    ("ubuntu-latest-16-cores", UBUNTU_2404 | UBUNTU_2604),
    ("ubuntu-latest-4-cores", UBUNTU_2404 | UBUNTU_2604),
    ("ubuntu-latest-8-cores", UBUNTU_2404 | UBUNTU_2604),
    ("ubuntu-slim", UBUNTU_2404),
    ("windows", WINDOWS_2022 | WINDOWS_2025 | WINDOWS_11_ARM | WINDOWS_11_VS2026_ARM),
    ("windows-11-arm", WINDOWS_11_ARM),
    ("windows-11-vs2026-arm", WINDOWS_11_VS2026_ARM),
    ("windows-2022", WINDOWS_2022),
    ("windows-2025", WINDOWS_2025),
    ("windows-2025-vs2026", WINDOWS_2025),
    ("windows-latest", WINDOWS_2025),
    ("windows-latest-8-cores", WINDOWS_2025),
    ("xcode-27", XCODE_27),
    ("xcode-27-xlarge", XCODE_27_XLARGE),
];

/// `latestRunnerImages`, sorted by the operating system.
pub(crate) static LATEST_RUNNER_IMAGES: &[(&str, LatestRunnerImage)] = &[
    ("macos", LatestRunnerImage { pin: "macos-26", rollout: "" }),
    ("ubuntu", LatestRunnerImage { pin: "ubuntu-24.04", rollout: "the image it points to until GitHub moves it to \"ubuntu-26.04\" in a rollout from 2026-10-19 to 2026-11-19" }),
    ("windows", LatestRunnerImage { pin: "windows-2025", rollout: "" }),
];

/// `runnerProviders`, in the order of v2, which is the order of matching.
pub(crate) static RUNNER_PROVIDERS: &[RunnerProvider] = &[
    RunnerProvider {
        name: "blacksmith",
        docs: "https://docs.blacksmith.sh/blacksmith-runners/overview",
        exact: &[],
        prefixes: &["blacksmith-"],
    },
    RunnerProvider {
        name: "depot",
        docs: "https://depot.dev/docs/github-actions/runner-types",
        exact: &[],
        prefixes: &["depot-ubuntu-", "depot-windows-", "depot-macos-"],
    },
    RunnerProvider {
        name: "namespace",
        docs: "https://namespace.so/docs/solutions/github-actions",
        exact: &[],
        prefixes: &["namespace-profile-", "nscloud-", "namespace-features:"],
    },
    RunnerProvider {
        name: "runson",
        docs: "https://runs-on.com/configuration/job-labels/",
        exact: &[],
        prefixes: &["runs-on=", "runs-on/", "runner=", "family=", "image=", "cpu=", "ram=", "spot=", "extras=", "pool=", "volume=", "retry=", "ami=", "sticky="],
    },
    RunnerProvider {
        name: "ubicloud",
        docs: "https://ubicloud.com/docs/github-actions-integration/runner-types",
        exact: &["ubicloud", "ubicloud-arm"],
        prefixes: &["ubicloud-standard-", "ubicloud-premium-"],
    },
    RunnerProvider {
        name: "warpbuild",
        docs: "https://www.warpbuild.com/docs/ci/cloud-runners",
        exact: &[],
        prefixes: &["warp-"],
    },
];

/// `runnerLabelRetirements`, in the order of v2.
pub(crate) static RUNNER_LABEL_RETIREMENTS: &[RunnerLabelRetirement] = &[
    RunnerLabelRetirement {
        label: "macos-14",
        deprecated: "2026-07-06",
        retired: "2026-11-02",
        use_instead: &["macos-15", "macos-26"],
        note: "GitHub fails jobs on it on scheduled brownout days in October 2026",
        source: "https://github.com/actions/runner-images/issues/13518",
    },
    RunnerLabelRetirement {
        label: "macos-14-large",
        deprecated: "2026-07-06",
        retired: "2026-11-02",
        use_instead: &["macos-15-large", "macos-26-large"],
        note: "GitHub fails jobs on it on scheduled brownout days in October 2026",
        source: "https://github.com/actions/runner-images/issues/13518",
    },
    RunnerLabelRetirement {
        label: "macos-14-xlarge",
        deprecated: "2026-07-06",
        retired: "2026-11-02",
        use_instead: &["macos-15-xlarge", "macos-26-xlarge"],
        note: "GitHub fails jobs on it on scheduled brownout days in October 2026",
        source: "https://github.com/actions/runner-images/issues/13518",
    },
    RunnerLabelRetirement {
        label: "ubuntu-22.04",
        deprecated: "2026-09-17",
        retired: "2027-04-17",
        use_instead: &["ubuntu-24.04", "ubuntu-26.04"],
        note: "GitHub fails jobs on it on scheduled brownout days before that",
        source: "https://github.com/actions/runner-images/issues/14254",
    },
    RunnerLabelRetirement {
        label: "ubuntu-22.04-arm",
        deprecated: "2026-09-17",
        retired: "2027-04-17",
        use_instead: &["ubuntu-24.04-arm", "ubuntu-26.04-arm"],
        note: "GitHub fails jobs on it on scheduled brownout days before that",
        source: "https://github.com/actions/runner-images/issues/14254",
    },
    RunnerLabelRetirement {
        label: "macos-13",
        deprecated: "",
        retired: "2025-12-04",
        use_instead: &["macos-15", "macos-26"],
        note: "",
        source: "https://github.com/actions/runner-images/issues/13046",
    },
    RunnerLabelRetirement {
        label: "macos-13-large",
        deprecated: "",
        retired: "2025-12-04",
        use_instead: &["macos-15-large", "macos-15-intel"],
        note: "",
        source: "https://github.com/actions/runner-images/issues/13046",
    },
    RunnerLabelRetirement {
        label: "macos-13-xlarge",
        deprecated: "",
        retired: "2025-12-04",
        use_instead: &["macos-15-xlarge", "macos-26-xlarge"],
        note: "",
        source: "https://github.com/actions/runner-images/issues/13046",
    },
    RunnerLabelRetirement {
        label: "macos-12",
        deprecated: "",
        retired: "2024-12-03",
        use_instead: &["macos-15", "macos-26"],
        note: "",
        source: "https://github.com/actions/runner-images/issues/10721",
    },
    RunnerLabelRetirement {
        label: "macos-10.15",
        deprecated: "",
        retired: "2022-12-01",
        use_instead: &["macos-15", "macos-26"],
        note: "",
        source: "https://github.com/actions/runner-images/issues/5583",
    },
    RunnerLabelRetirement {
        label: "ubuntu-20.04",
        deprecated: "",
        retired: "2025-04-15",
        use_instead: &["ubuntu-24.04", "ubuntu-26.04"],
        note: "",
        source: "https://github.com/actions/runner-images/issues/11101",
    },
    RunnerLabelRetirement {
        label: "ubuntu-18.04",
        deprecated: "",
        retired: "2023-04-03",
        use_instead: &["ubuntu-24.04", "ubuntu-26.04"],
        note: "",
        source: "https://github.com/actions/runner-images/issues/6002",
    },
    RunnerLabelRetirement {
        label: "windows-2019",
        deprecated: "",
        retired: "2025-06-30",
        use_instead: &["windows-2022", "windows-2025"],
        note: "",
        source: "https://github.com/actions/runner-images/issues/12045",
    },
    RunnerLabelRetirement {
        label: "windows-2016",
        deprecated: "",
        retired: "2022-04-01",
        use_instead: &["windows-2022", "windows-2025"],
        note: "",
        source: "https://github.com/actions/runner-images/issues/5238",
    },
];
