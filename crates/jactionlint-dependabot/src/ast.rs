//! The syntax tree of a Dependabot configuration file (.github/dependabot.yml), as dependabot_ast.go. Every node has
//! the position where it starts in the source. A key which the file does not set is `None`; a list key which is set
//! but is not a list is `None` too, and an empty list is `Some(vec![])`.
//!
//! <https://docs.github.com/en/code-security/dependabot/working-with-dependabot/dependabot-options-reference>

use jactionlint_workflow::ast::{Bool, Int, Pos, Str};

/// The root of the syntax tree (`Dependabot`).
#[derive(Debug, Clone, Default)]
pub struct Dependabot {
    /// "version". Dependabot supports only version 2.
    pub version: Option<Int>,
    /// "updates". Each item configures the updates of one package ecosystem.
    pub updates: Option<Vec<DependabotUpdate>>,
    /// "registries" in the order of the source.
    pub registries: Vec<DependabotRegistry>,
    /// "multi-ecosystem-groups" in the order of the source.
    pub multi_ecosystem_groups: Vec<DependabotMultiEcosystemGroup>,
    /// "enable-beta-ecosystems".
    pub enable_beta_ecosystems: Option<Bool>,
    /// The position of the top-level mapping.
    pub pos: Pos,
}

impl Dependabot {
    /// The items of "updates", none when the key is missing or invalid.
    pub fn updates(&self) -> &[DependabotUpdate] {
        self.updates.as_deref().unwrap_or_default()
    }
}

/// An item of "updates" (`DependabotUpdate`).
#[derive(Debug, Clone, Default)]
pub struct DependabotUpdate {
    /// The position of the item.
    pub pos: Pos,
    /// "package-ecosystem", such as "npm" or "github-actions".
    pub package_ecosystem: Option<Str>,
    pub directory: Option<Str>,
    pub directories: Option<Vec<Str>>,
    pub schedule: Option<DependabotSchedule>,
    pub allow: Option<Vec<DependabotAllow>>,
    pub assignees: Option<Vec<Str>>,
    pub commit_message: Option<DependabotCommitMessage>,
    pub cooldown: Option<DependabotCooldown>,
    pub exclude_paths: Option<Vec<Str>>,
    /// "groups" in the order of the source.
    pub groups: Vec<DependabotGroup>,
    pub ignore: Option<Vec<DependabotIgnore>>,
    /// "insecure-external-code-execution": "allow" or "deny".
    pub insecure_external_code_execution: Option<Str>,
    pub labels: Option<Vec<Str>>,
    pub milestone: Option<Int>,
    /// "multi-ecosystem-group": the name of an item of [`Dependabot::multi_ecosystem_groups`].
    pub multi_ecosystem_group: Option<Str>,
    pub open_pull_requests_limit: Option<Int>,
    /// "patterns", which is used with "multi-ecosystem-group".
    pub patterns: Option<Vec<Str>>,
    pub pull_request_branch_name: Option<DependabotBranchName>,
    /// "rebase-strategy": "auto" or "disabled".
    pub rebase_strategy: Option<Str>,
    /// "registries": each item is the name of a registry or "*".
    pub registries: Option<Vec<Str>>,
    pub reviewers: Option<Vec<Str>>,
    pub target_branch: Option<Str>,
    pub vendor: Option<Bool>,
    pub versioning_strategy: Option<Str>,
}

impl DependabotUpdate {
    /// The entries of "directories", none when it is not set.
    pub fn directories(&self) -> &[Str] {
        self.directories.as_deref().unwrap_or_default()
    }

    /// The items of "ignore", none when it is not set.
    pub fn ignore(&self) -> &[DependabotIgnore] {
        self.ignore.as_deref().unwrap_or_default()
    }
}

/// "schedule" of an update or a multi-ecosystem group (`DependabotSchedule`).
#[derive(Debug, Clone, Default)]
pub struct DependabotSchedule {
    /// The position of the "schedule" key.
    pub pos: Pos,
    /// "interval", such as "daily" or "weekly".
    pub interval: Option<Str>,
    pub day: Option<Str>,
    /// "time", in the format HH:MM.
    pub time: Option<Str>,
    /// "timezone", an IANA timezone name.
    pub timezone: Option<Str>,
    /// "cronjob", which is used with the interval "cron".
    pub cronjob: Option<Str>,
}

/// An item of "allow" (`DependabotAllow`).
#[derive(Debug, Clone, Default)]
pub struct DependabotAllow {
    pub pos: Pos,
    pub dependency_name: Option<Str>,
    pub dependency_type: Option<Str>,
}

/// An item of "ignore" (`DependabotIgnore`).
#[derive(Debug, Clone, Default)]
pub struct DependabotIgnore {
    pub pos: Pos,
    pub dependency_name: Option<Str>,
    pub versions: Option<Vec<Str>>,
    pub update_types: Option<Vec<Str>>,
}

/// "commit-message" (`DependabotCommitMessage`).
#[derive(Debug, Clone, Default)]
pub struct DependabotCommitMessage {
    /// The position of the "commit-message" key.
    pub pos: Pos,
    pub prefix: Option<Str>,
    pub prefix_development: Option<Str>,
    /// "include": "scope".
    pub include: Option<Str>,
}

/// "cooldown" of an update (`DependabotCooldown`). It delays updating to a version until it is old enough.
#[derive(Debug, Clone, Default)]
pub struct DependabotCooldown {
    /// The position of the "cooldown" key.
    pub pos: Pos,
    /// "default-days", `None` when the key is missing or its value is not a valid integer.
    pub default_days: Option<Int>,
    /// Whether "default-days" is written, valid or not.
    pub has_default_days: bool,
    pub semver_major_days: Option<Int>,
    pub semver_minor_days: Option<Int>,
    pub semver_patch_days: Option<Int>,
    pub include: Option<Vec<Str>>,
    pub exclude: Option<Vec<Str>>,
}

/// An item of "groups" of an update; the key of the mapping is the name (`DependabotGroup`).
#[derive(Debug, Clone, Default)]
pub struct DependabotGroup {
    /// The position of the name of the group.
    pub pos: Pos,
    pub name: Str,
    /// "applies-to": "version-updates" or "security-updates".
    pub applies_to: Option<Str>,
    /// "dependency-type": "development" or "production".
    pub dependency_type: Option<Str>,
    pub group_by: Option<Str>,
    pub patterns: Option<Vec<Str>>,
    pub exclude_patterns: Option<Vec<Str>>,
    pub update_types: Option<Vec<Str>>,
}

/// "pull-request-branch-name" (`DependabotBranchName`).
#[derive(Debug, Clone, Default)]
pub struct DependabotBranchName {
    /// The position of the key.
    pub pos: Pos,
    pub separator: Option<Str>,
}

/// An item of "registries"; the key of the mapping is the name (`DependabotRegistry`).
#[derive(Debug, Clone, Default)]
pub struct DependabotRegistry {
    /// The position of the name of the registry.
    pub pos: Pos,
    /// The name which updates refer to.
    pub name: Str,
    /// "type", such as "npm-registry".
    pub type_: Option<Str>,
    pub url: Option<Str>,
    pub username: Option<Str>,
    pub password: Option<Str>,
    pub key: Option<Str>,
    pub token: Option<Str>,
    pub replaces_base: Option<Bool>,
    /// The other keys. They depend on the type of the registry and new ones are added over time (for OIDC, for
    /// example), so they are not validated.
    pub settings: Vec<DependabotSetting>,
}

/// A key-value pair whose key jactionlint does not know (`DependabotSetting`).
#[derive(Debug, Clone, Default)]
pub struct DependabotSetting {
    pub key: Str,
    pub value: Str,
}

/// An item of "multi-ecosystem-groups"; the key of the mapping is the name (`DependabotMultiEcosystemGroup`). It makes
/// updates of several package ecosystems share one pull request.
#[derive(Debug, Clone, Default)]
pub struct DependabotMultiEcosystemGroup {
    /// The position of the name of the group.
    pub pos: Pos,
    /// The name which updates refer to with "multi-ecosystem-group".
    pub name: Str,
    pub schedule: Option<DependabotSchedule>,
    pub assignees: Option<Vec<Str>>,
    pub reviewers: Option<Vec<Str>>,
    pub labels: Option<Vec<Str>>,
    pub milestone: Option<Int>,
    pub target_branch: Option<Str>,
    pub commit_message: Option<DependabotCommitMessage>,
    pub pull_request_branch_name: Option<DependabotBranchName>,
    pub open_pull_requests_limit: Option<Int>,
}
