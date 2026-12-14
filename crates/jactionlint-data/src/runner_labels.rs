//! The labels of runners: those of the GitHub-hosted runners and the operating systems they run
//! (rule_runner_label.go), the labels of the hosted-runner providers (runner_label_providers.go), and when GitHub
//! retires a label (runner_label_retirement.go). Unlike the other tables these are written by hand in v2.

#[cfg(test)]
#[path = "runner_labels_tests.rs"]
mod tests;

use crate::runner_labels_data::{
    DEFAULT_RUNNER_OS_COMPATS, GITHUB_HOSTED_RUNNER_LABELS, LATEST_RUNNER_IMAGES, RUNNER_LABEL_RETIREMENTS,
    RUNNER_PROVIDERS, SELF_HOSTED_RUNNER_PRESET_OS_LABELS, SELF_HOSTED_RUNNER_PRESET_OTHER_LABELS,
};
use jactionlint_core::gofmt::{go_equal_fold, go_quote, go_to_lower, quotes};
use std::time::{SystemTime, UNIX_EPOCH};

/// The runner images a label can run on, one bit for each image (`runnerOSCompat`). Two labels of one job conflict
/// when they share no bit.
pub type RunnerOsCompat = u32;

/// The bits of [`RunnerOsCompat`] (`compatUbuntu2204` and the like), and where the moving `-latest` labels point
/// (`compatUbuntuLatest` and the like).
pub mod compat {
    pub use crate::runner_labels_data::bits::*;
    pub use crate::runner_labels_data::latest::*;

    /// No image (`compatInvalid`).
    pub const INVALID: super::RunnerOsCompat = 0;
}

/// The labels of the GitHub-hosted runners, in lower case (`allGitHubHostedRunnerLabels`).
/// https://docs.github.com/en/actions/using-github-hosted-runners/about-github-hosted-runners
pub fn github_hosted_runner_labels() -> &'static [&'static str] {
    GITHUB_HOSTED_RUNNER_LABELS
}

/// The default labels of a self-hosted runner that name its operating system (`selfHostedRunnerPresetOSLabels`).
/// https://docs.github.com/en/actions/hosting-your-own-runners/using-self-hosted-runners-in-a-workflow#using-default-labels-to-route-jobs
pub fn self_hosted_runner_preset_os_labels() -> &'static [&'static str] {
    SELF_HOSTED_RUNNER_PRESET_OS_LABELS
}

/// The other default labels of a self-hosted runner (`selfHostedRunnerPresetOtherLabels`).
pub fn self_hosted_runner_preset_other_labels() -> &'static [&'static str] {
    SELF_HOSTED_RUNNER_PRESET_OTHER_LABELS
}

/// The images that the GitHub-hosted label or the operating system label of a self-hosted runner can run on
/// (`defaultRunnerOSCompats[label]`). The lookup is exact: the caller lower-cases the label.
pub fn default_runner_os_compat(label: &str) -> Option<RunnerOsCompat> {
    DEFAULT_RUNNER_OS_COMPATS.binary_search_by(|(l, _)| (*l).cmp(label)).ok().map(|i| DEFAULT_RUNNER_OS_COMPATS[i].1)
}

/// Every label of [`default_runner_os_compat`] with its images, sorted by label.
pub fn default_runner_os_compats() -> &'static [(&'static str, RunnerOsCompat)] {
    DEFAULT_RUNNER_OS_COMPATS
}

/// What the `-latest` labels of one operating system mean for suggestions (`latestRunnerImage`).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct LatestRunnerImage {
    /// The fixed label of the image behind the `-latest` label, without a size suffix, such as `ubuntu-24.04`.
    pub pin: &'static str,
    /// A move of the label that is in progress or announced, or `""` when the label is stable.
    pub rollout: &'static str,
}

/// The image of the `-latest` labels of the operating system prefix, `ubuntu` for `ubuntu-latest`
/// (`latestRunnerImages[os]`). Exact.
pub fn latest_runner_image(os: &str) -> Option<&'static LatestRunnerImage> {
    LATEST_RUNNER_IMAGES.binary_search_by(|(o, _)| (*o).cmp(os)).ok().map(|i| &LATEST_RUNNER_IMAGES[i].1)
}

/// The images of the `-latest` labels by operating system prefix, sorted.
pub fn latest_runner_images() -> &'static [(&'static str, LatestRunnerImage)] {
    LATEST_RUNNER_IMAGES
}

/// A service that hosts runners for GitHub Actions and names them with labels of its own (`runnerProvider`).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct RunnerProvider {
    /// The name in the configuration (`self-hosted-runner.providers`), in lower case.
    pub name: &'static str,
    /// Where the label format is documented.
    pub docs: &'static str,
    /// Labels that are the whole label, in lower case.
    pub exact: &'static [&'static str],
    /// The starts of labels, in lower case. A label must have something after the prefix.
    pub prefixes: &'static [&'static str],
}

impl RunnerProvider {
    /// Whether the label, already in lower case, is one of the provider (`runnerProvider.matches`).
    pub fn matches(&self, lower: &str) -> bool {
        self.exact.contains(&lower) || self.prefixes.iter().any(|p| lower.len() > p.len() && lower.starts_with(p))
    }
}

/// The hosted-runner providers, in the order in which labels are matched (`runnerProviders`).
pub fn runner_providers() -> &'static [RunnerProvider] {
    RUNNER_PROVIDERS
}

/// The names that `self-hosted-runner.providers` accepts (`runnerProviderNames`).
pub fn runner_provider_names() -> Vec<&'static str> {
    RUNNER_PROVIDERS.iter().map(|p| p.name).collect()
}

/// An error for a name that is not a provider, case insensitively (`validateRunnerProviders`).
pub fn validate_runner_providers<S: AsRef<str>>(names: &[S]) -> Result<(), String> {
    let known = runner_provider_names();
    for n in names {
        let n = n.as_ref();
        if !known.contains(&go_to_lower(n).as_str()) {
            return Err(format!(
                "unknown provider {} in \"self-hosted-runner.providers\". available providers are {}",
                go_quote(n),
                quotes(&known)
            ));
        }
    }
    Ok(())
}

/// The name of the provider whose label the string is, among the enabled ones, matching case insensitively
/// (`runnerProviderOf`). `enabled` is the value of `self-hosted-runner.providers`: `None` means every provider, an
/// empty list none.
pub fn runner_provider_of<S: AsRef<str>>(label: &str, enabled: Option<&[S]>) -> Option<&'static str> {
    let l = go_to_lower(label);
    RUNNER_PROVIDERS
        .iter()
        .filter(|p| enabled.is_none_or(|e| e.iter().any(|n| go_equal_fold(n.as_ref(), p.name))))
        .find(|p| p.matches(&l))
        .map(|p| p.name)
}

/// A day of the calendar, in UTC.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub struct Day {
    pub year: i32,
    pub month: u32,
    pub day: u32,
}

impl Day {
    /// Parses `YYYY-MM-DD`, as `time.Parse("2006-01-02", s)`.
    pub fn parse(s: &str) -> Option<Day> {
        let b = s.as_bytes();
        if b.len() != 10 || b[4] != b'-' || b[7] != b'-' {
            return None;
        }
        let num = |r: std::ops::Range<usize>| -> Option<u32> {
            b[r.clone()].iter().all(u8::is_ascii_digit).then(|| s[r].parse().ok())?
        };
        let (year, month, day) = (num(0..4)? as i32, num(5..7)?, num(8..10)?);
        if !(1..=12).contains(&month) || day < 1 || day > days_in_month(year, month) {
            return None;
        }
        Some(Day { year, month, day })
    }

    /// The day of the time, given in seconds since the Unix epoch.
    pub fn from_unix_seconds(secs: i64) -> Day {
        // civil_from_days of http://howardhinnant.github.io/date_algorithms.html
        let z = secs.div_euclid(86_400) + 719_468;
        let era = z.div_euclid(146_097);
        let doe = z.rem_euclid(146_097);
        let yoe = (doe - doe / 1460 + doe / 36_524 - doe / 146_096) / 365;
        let doy = doe - (365 * yoe + yoe / 4 - yoe / 100);
        let mp = (5 * doy + 2) / 153;
        let day = (doy - (153 * mp + 2) / 5 + 1) as u32;
        let month = if mp < 10 { mp + 3 } else { mp - 9 } as u32;
        let year = (yoe + era * 400 + i64::from(month <= 2)) as i32;
        Day { year, month, day }
    }

    /// The day of the time, in UTC.
    pub fn of(t: SystemTime) -> Day {
        match t.duration_since(UNIX_EPOCH) {
            Ok(d) => Day::from_unix_seconds(d.as_secs() as i64),
            Err(e) => {
                let d = e.duration();
                let secs = d.as_secs() as i64 + i64::from(d.subsec_nanos() > 0);
                Day::from_unix_seconds(-secs)
            }
        }
    }

    /// Today, in UTC.
    pub fn today() -> Day {
        Day::of(SystemTime::now())
    }
}

fn days_in_month(year: i32, month: u32) -> u32 {
    match month {
        2 if year % 4 == 0 && (year % 100 != 0 || year % 400 == 0) => 29,
        2 => 28,
        4 | 6 | 9 | 11 => 30,
        _ => 31,
    }
}

/// What is known about the end of life of a label of a GitHub-hosted runner (`runnerLabelRetirement`).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct RunnerLabelRetirement {
    /// The default label of the runner image, in lower case.
    pub label: &'static str,
    /// The day GitHub started the deprecation (YYYY-MM-DD), or `""`. Informational.
    pub deprecated: &'static str,
    /// The first day on which a job on the label gets no runner (YYYY-MM-DD).
    pub retired: &'static str,
    /// The labels to move to, best first (`use`).
    pub use_instead: &'static [&'static str],
    /// What else is known before the date, such as brownouts, or `""`.
    pub note: &'static str,
    /// The announcement.
    pub source: &'static str,
}

impl RunnerLabelRetirement {
    /// The first day on which the label is gone (`retiredOn`).
    pub fn retired_on(&self) -> Day {
        Day::parse(self.retired)
            .unwrap_or_else(|| panic!("invalid date {:?} in RUNNER_LABEL_RETIREMENTS", self.retired))
    }

    /// Whether the label is gone on the day (`isRetired`). The day of the retirement counts.
    pub fn is_retired(&self, today: Day) -> bool {
        today >= self.retired_on()
    }

    /// The successors as `"a" or "b"` (`useText`).
    pub fn use_text(&self) -> String {
        self.use_instead.iter().map(|u| go_quote(u)).collect::<Vec<_>>().join(" or ")
    }
}

/// The retirement of the label, matching case insensitively (`runnerLabelRetirementOf`).
pub fn runner_label_retirement_of(label: &str) -> Option<&'static RunnerLabelRetirement> {
    let l = go_to_lower(label);
    RUNNER_LABEL_RETIREMENTS.iter().find(|r| r.label == l)
}

/// Every known retirement, announced first, then the retired labels (`runnerLabelRetirements`).
pub fn runner_label_retirements() -> &'static [RunnerLabelRetirement] {
    RUNNER_LABEL_RETIREMENTS
}
