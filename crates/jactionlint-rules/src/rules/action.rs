//! The port of rule_action.go: the `uses:` of steps (the format of the value, the pinning policy of
//! `unpinned-uses`), the inputs of popular actions and of local actions, and the metadata of local actions.
//!

use std::sync::{Arc, LazyLock};

use jactionlint_config::gopath;
use jactionlint_core::Error;
use jactionlint_core::gofmt::{go_quote, go_to_lower, sorted_quotes};
use jactionlint_data::popular_actions::popular_action;
use jactionlint_github::OnlineSession;
use jactionlint_workflow::ast::{Exec, ExecAction, Pos, Step, Workflow};
use jactionlint_workflow::comments::CommentIndex;
use jactionlint_workflow::uses::{
    SELF_REPOSITORY_USES_PREFIX, USES_PROBLEM_EMPTY_PART, USES_PROBLEM_OWNER_MISSING, UsesKind, UsesRef,
    self_repository_problem,
};
use regex::Regex;

use crate::pass::{Pass, VisitResult};
use crate::rule::{ActionScope, Rule, RuleBase, RuleFactory};
use crate::rules::actions_lock::WorkflowLock;
use crate::rules::unpinned_images::config_or_default;
use crate::support::action_metadata::{ActionMetadata, ActionMetadataRuns, LocalActionsCache};
use crate::support::online::{remote_action, remote_action_lookup};
use crate::support::popular::{PopularRefSource, known_popular_action, resolve_popular_spec};
use crate::support::unpinned_uses::{reads_actions_lock, unpinned_uses_message};

/// `BrandingColors`: the colors allowed at branding.color in action.yml, sorted.
/// https://docs.github.com/en/actions/creating-actions/metadata-syntax-for-github-actions#brandingcolor
pub static BRANDING_COLORS: &[&str] =
    &["black", "blue", "gray-dark", "green", "orange", "purple", "red", "white", "yellow"];

/// `BrandingIcons`: the icon names allowed at branding.icon in action.yml, sorted.
/// https://docs.github.com/en/actions/creating-actions/metadata-syntax-for-github-actions#brandingicon
pub static BRANDING_ICONS: &[&str] = &[
    "activity",
    "airplay",
    "alert-circle",
    "alert-octagon",
    "alert-triangle",
    "align-center",
    "align-justify",
    "align-left",
    "align-right",
    "anchor",
    "aperture",
    "archive",
    "arrow-down",
    "arrow-down-circle",
    "arrow-down-left",
    "arrow-down-right",
    "arrow-left",
    "arrow-left-circle",
    "arrow-right",
    "arrow-right-circle",
    "arrow-up",
    "arrow-up-circle",
    "arrow-up-left",
    "arrow-up-right",
    "at-sign",
    "award",
    "bar-chart",
    "bar-chart-2",
    "battery",
    "battery-charging",
    "bell",
    "bell-off",
    "bluetooth",
    "bold",
    "book",
    "book-open",
    "bookmark",
    "box",
    "briefcase",
    "calendar",
    "camera",
    "camera-off",
    "cast",
    "check",
    "check-circle",
    "check-square",
    "chevron-down",
    "chevron-left",
    "chevron-right",
    "chevron-up",
    "chevrons-down",
    "chevrons-left",
    "chevrons-right",
    "chevrons-up",
    "circle",
    "clipboard",
    "clock",
    "cloud",
    "cloud-drizzle",
    "cloud-lightning",
    "cloud-off",
    "cloud-rain",
    "cloud-snow",
    "code",
    "command",
    "compass",
    "copy",
    "corner-down-left",
    "corner-down-right",
    "corner-left-down",
    "corner-left-up",
    "corner-right-down",
    "corner-right-up",
    "corner-up-left",
    "corner-up-right",
    "cpu",
    "credit-card",
    "crop",
    "crosshair",
    "database",
    "delete",
    "disc",
    "dollar-sign",
    "download",
    "download-cloud",
    "droplet",
    "edit",
    "edit-2",
    "edit-3",
    "external-link",
    "eye",
    "eye-off",
    "fast-forward",
    "feather",
    "file",
    "file-minus",
    "file-plus",
    "file-text",
    "film",
    "filter",
    "flag",
    "folder",
    "folder-minus",
    "folder-plus",
    "gift",
    "git-branch",
    "git-commit",
    "git-merge",
    "git-pull-request",
    "globe",
    "grid",
    "hard-drive",
    "hash",
    "headphones",
    "heart",
    "help-circle",
    "home",
    "image",
    "inbox",
    "info",
    "italic",
    "layers",
    "layout",
    "life-buoy",
    "link",
    "link-2",
    "list",
    "loader",
    "lock",
    "log-in",
    "log-out",
    "mail",
    "map",
    "map-pin",
    "maximize",
    "maximize-2",
    "menu",
    "message-circle",
    "message-square",
    "mic",
    "mic-off",
    "minimize",
    "minimize-2",
    "minus",
    "minus-circle",
    "minus-square",
    "monitor",
    "moon",
    "more-horizontal",
    "more-vertical",
    "move",
    "music",
    "navigation",
    "navigation-2",
    "octagon",
    "package",
    "paperclip",
    "pause",
    "pause-circle",
    "percent",
    "phone",
    "phone-call",
    "phone-forwarded",
    "phone-incoming",
    "phone-missed",
    "phone-off",
    "phone-outgoing",
    "pie-chart",
    "play",
    "play-circle",
    "plus",
    "plus-circle",
    "plus-square",
    "pocket",
    "power",
    "printer",
    "radio",
    "refresh-ccw",
    "refresh-cw",
    "repeat",
    "rewind",
    "rotate-ccw",
    "rotate-cw",
    "rss",
    "save",
    "scissors",
    "search",
    "send",
    "server",
    "settings",
    "share",
    "share-2",
    "shield",
    "shield-off",
    "shopping-bag",
    "shopping-cart",
    "shuffle",
    "sidebar",
    "skip-back",
    "skip-forward",
    "slash",
    "sliders",
    "smartphone",
    "speaker",
    "square",
    "star",
    "stop-circle",
    "sun",
    "sunrise",
    "sunset",
    "table",
    "tablet",
    "tag",
    "target",
    "terminal",
    "thermometer",
    "thumbs-down",
    "thumbs-up",
    "toggle-left",
    "toggle-right",
    "trash",
    "trash-2",
    "trending-down",
    "trending-up",
    "triangle",
    "truck",
    "tv",
    "type",
    "umbrella",
    "underline",
    "unlock",
    "upload",
    "upload-cloud",
    "user",
    "user-check",
    "user-minus",
    "user-plus",
    "user-x",
    "users",
    "video",
    "video-off",
    "voicemail",
    "volume",
    "volume-1",
    "volume-2",
    "volume-x",
    "watch",
    "wifi",
    "wifi-off",
    "wind",
    "x",
    "x-circle",
    "x-square",
    "zap",
    "zap-off",
    "zoom-in",
    "zoom-out",
];

/// `isImageOnDockerRegistry`.
/// https://docs.github.com/en/actions/creating-actions/metadata-syntax-for-github-actions#runsimage
fn is_image_on_docker_registry(image: &str) -> bool {
    ["docker://", "gcr.io/", "pkg.dev/", "ghcr.io/", "docker.io/"].iter().any(|p| image.starts_with(p))
}

/// `isURLUses`: the value of `uses:` starts like the URL of a repository.
pub fn is_url_uses(spec: &str) -> bool {
    spec.starts_with("https://") || spec.starts_with("http://")
}

/// `repoOfURLUses`: the `{owner}/{repo}[/{path}]@{ref}` of a `uses:` written as the URL of a repository, which the
/// rules that look at the repository of an action read instead (forbidden-uses, required-actions). A value which is
/// not a URL is returned as it is.
pub fn repo_of_url_uses(spec: &str) -> &str {
    if !is_url_uses(spec) {
        return spec;
    }
    let rest = &spec[spec.find("://").map_or(0, |i| i + 3)..];
    match rest.split_once('/') {
        Some((_, repo)) => repo,
        None => spec,
    }
}

/// `reNewlineWithIndent`. Go's `\s` is ASCII.
static RE_NEWLINE_WITH_INDENT: LazyLock<Regex> =
    LazyLock::new(|| Regex::new(r"[\t\n\x0C\r ]*\r?\n[\t\n\x0C\r ]*").unwrap());

/// The inputs of an action as `checkAction` reads them: from the data set of popular actions or from the metadata
/// of a local action. The order does not matter: the findings are sorted.
struct InputSpec<'a> {
    id: &'a str,
    name: &'a str,
    required: bool,
    deprecated: bool,
    deprecation_message: &'a str,
}

fn local_inputs(meta: &ActionMetadata) -> Vec<InputSpec<'_>> {
    meta.inputs()
        .map(|(id, i)| InputSpec {
            id,
            name: &i.name,
            required: i.required,
            deprecated: i.deprecated,
            deprecation_message: &i.deprecation_message,
        })
        .collect()
}

/// `RuleAction`: checks the actions which steps run.
pub struct RuleAction {
    base: RuleBase,
    cache: Arc<LocalActionsCache>,
    /// The findings about a local action itself (see `report_once`).
    shared: Vec<Error>,
    /// The comments of the file being checked, for the version comments of the steps.
    comments: Option<CommentIndex>,
    /// The Actions lock file as it applies to the workflow, `None` when it does not (see `WorkflowLock::of`).
    lock: Option<WorkflowLock>,
    /// `online`: reads the metadata of the actions which are not in the data set; `None` when the online checks are
    /// off.
    online: Option<Arc<OnlineSession>>,
}

impl RuleAction {
    /// `NewRuleAction`.
    pub fn new(cache: Arc<LocalActionsCache>) -> RuleAction {
        RuleAction {
            base: RuleBase::new(
                "action",
                "Checks for popular actions released on GitHub, local actions, and action calls at \"uses:\"",
            ),
            cache,
            shared: Vec::new(),
            comments: None,
            lock: None,
            online: None,
        }
    }

    /// `lockPins`: whether the Actions lock file pins the action for the workflow, which makes a `uses:` with a tag
    /// pinned for unpinned-uses. The option "actions-lock" of unpinned-uses turns it off.
    fn lock_pins(&self, r: &UsesRef) -> bool {
        self.lock.as_ref().is_some_and(|l| reads_actions_lock(self.base.config()) && l.pins(r))
    }

    /// `checkRepoAction`: `{owner}/{repo}@{ref}` or `{owner}/{repo}/{path}@{ref}`.
    fn check_repo_action(&mut self, r: &UsesRef, exec: &ExecAction, pos: Pos) {
        let spec = &r.raw;
        if r.kind == UsesKind::Invalid {
            self.invalid_action_format(pos, spec, r.problem);
            if r.problem != USES_PROBLEM_EMPTY_PART {
                return;
            }
        }

        if let Some(msg) = unpinned_uses_message(self.base.config(), r, false)
            && !self.lock_pins(r)
        {
            self.base.report_id("unpinned-uses", pos, msg);
        }

        let Some(ps) = resolve_popular_spec(r, exec.uses.as_ref(), self.comments.as_ref(), known_popular_action) else {
            if self.base.debug_enabled() {
                self.base.debug(&format!("This action is not found in popular actions data set: {spec}"));
            }
            self.check_remote_action(r, exec, pos);
            return;
        };
        let Some(meta) = popular_action(&ps.key) else {
            // Not in the data set of inputs, but known to run on a runtime which is gone
            let mut msg = format!(
                "the runner of {} action is too old to run on GitHub Actions{}. update the action's version to fix this issue",
                go_quote(spec),
                ps.note()
            );
            if ps.source == PopularRefSource::FromComment {
                msg += ", or the version comment if it is out of date";
            }
            self.base.report_id("outdated-action-runner", pos, msg);
            return;
        };
        if meta.skip_inputs {
            if self.base.debug_enabled() {
                self.base.debug(&format!("This action skips to check inputs: {}", ps.key));
            }
            return;
        }

        let inputs: Vec<InputSpec<'_>> = meta
            .inputs
            .iter()
            .map(|(id, i)| InputSpec {
                id,
                name: i.name,
                required: i.required,
                deprecated: i.deprecated,
                deprecation_message: i.deprecation_message,
            })
            .collect();
        self.check_action(&inputs, exec, pos, &ps.describe(spec));
    }

    /// `checkRemoteAction`: checks the inputs of an action which is not in the data set against its action.yml at the
    /// pinned ref, read from GitHub with --online. When the metadata cannot be read nothing is reported.
    fn check_remote_action(&mut self, r: &UsesRef, exec: &ExecAction, pos: Pos) {
        let Some(online) = self.online.clone() else { return };
        if !remote_action_lookup(r) {
            return;
        }
        let meta = match remote_action(&online, &r.owner, &r.repo, &r.subpath, &r.reference) {
            Ok(Some(m)) => m,
            res => {
                if self.base.debug_enabled() {
                    let err = match res {
                        Err(e) => e.to_string(),
                        _ => "<nil>".to_string(),
                    };
                    self.base.debug(&format!("{}: no action metadata to check the inputs against: {err}", r.raw));
                }
                return;
            }
        };
        if self.base.debug_enabled() {
            self.base.debug(&format!("Checking the inputs of {} against its metadata read from GitHub", r.raw));
        }
        let inputs = local_inputs(&meta);
        self.check_action(
            &inputs,
            exec,
            pos,
            &format!("{} (action.yml read from GitHub with --online)", go_quote(&r.raw)),
        );
    }

    /// `checkURLAction`: `uses: https://{host}/{owner}/{repo}[/{path}]@{ref}`, which Forgejo and Gitea accept. It
    /// follows the pinning policy of "unpinned-uses" for {owner}/{repo}, and is not looked up in the data of the
    /// actions of GitHub, since the action at another host is another action.
    fn check_url_action(&mut self, spec: &str, pos: Pos) {
        let rest = &spec[spec.find("://").map_or(0, |i| i + 3)..];
        let (host, repo_path, has_path) = match rest.split_once('/') {
            Some((h, p)) => (h, p, true),
            None => (rest, "", false),
        };
        let mut r = None;
        let problem = if host.is_empty() || host.contains(['@', ' ']) {
            "host is missing"
        } else if !has_path {
            USES_PROBLEM_OWNER_MISSING
        } else {
            let u = UsesRef::parse(repo_path);
            let p = if u.kind == UsesKind::Invalid { u.problem } else { "" };
            r = Some(u);
            p
        };
        if !problem.is_empty() {
            let platform = config_or_default(self.base.config()).platform_name().to_string();
            self.base.report_id(
                "invalid-uses",
                pos,
                format!(
                    "specifying action {} in invalid format because {problem}. available formats are \"{{owner}}/{{repo}}@{{ref}}\", \"{{owner}}/{{repo}}/{{path}}@{{ref}}\" or, with the platform {}, \"https://{{host}}/{{owner}}/{{repo}}[/{{path}}]@{{ref}}\"",
                    go_quote(spec),
                    go_quote(&platform)
                ),
            );
            return;
        }
        let Some(mut r) = r else { return };
        r.raw = spec.to_string(); // the message names the whole value
        if let Some(msg) = unpinned_uses_message(self.base.config(), &r, false) {
            self.base.report_id("unpinned-uses", pos, msg);
        }
    }

    fn invalid_action_format(&mut self, pos: Pos, spec: &str, why: &str) {
        self.base.report_id(
            "invalid-uses",
            pos,
            format!(
                "specifying action {} in invalid format because {why}. available formats are \"{{owner}}/{{repo}}@{{ref}}\" or \"{{owner}}/{{repo}}/{{path}}@{{ref}}\"",
                go_quote(spec)
            ),
        );
    }

    fn missing_runs_prop(&mut self, pos: Pos, prop: &str, ty: &str, action: &str, path: &str) {
        let msg = format!(
            "{} is required in \"runs\" section because {} is a {ty} action. the action is defined at {}",
            go_quote(prop),
            go_quote(action),
            go_quote(&self.shown(path))
        );
        self.base.report_id("invalid-local-action", pos, msg);
    }

    fn check_invalid_runs_props(
        &mut self,
        pos: Pos,
        r: &ActionMetadataRuns,
        ty: &str,
        action: &str,
        path: &str,
        props: &[&str],
    ) {
        for prop in props {
            let invalid = match *prop {
                "main" => !r.main.is_empty(),
                "pre" => !r.pre.is_empty(),
                "pre-if" => !r.pre_if.is_empty(),
                "post" => !r.post.is_empty(),
                "post-if" => !r.post_if.is_empty(),
                "steps" => r.steps.as_ref().is_some_and(|s| !s.is_empty()),
                "image" => !r.image.is_empty(),
                "pre-entrypoint" => !r.pre_entrypoint.is_empty(),
                "entrypoint" => !r.entrypoint.is_empty(),
                "post-entrypoint" => !r.post_entrypoint.is_empty(),
                "args" => r.args.is_some(),
                "env" => r.env.is_some(),
                _ => false,
            };
            if invalid {
                let msg = format!(
                    "{} is not allowed in \"runs\" section because {} is a {ty} action. the action is defined at {}",
                    go_quote(prop),
                    go_quote(action),
                    go_quote(&self.shown(path))
                );
                self.base.report_id("invalid-local-action", pos, msg);
            }
        }
    }

    fn check_runs_file_exists(&mut self, file: &str, dir: &str, prop: &str, name: &str, pos: Pos) {
        if file.is_empty() {
            return;
        }
        let p = gopath::join(&[dir, file]);
        if std::fs::metadata(&p).is_err_and(|e| e.kind() == std::io::ErrorKind::NotFound) {
            let msg = format!(
                "file {} does not exist in {}. it is specified at {} key in \"runs\" section in {} action",
                go_quote(file),
                go_quote(&self.shown(dir)),
                go_quote(prop),
                go_quote(name)
            );
            self.base.report_id("invalid-local-action", pos, msg);
        }
    }

    /// https://docs.github.com/en/actions/creating-actions/metadata-syntax-for-github-actions#runs-for-docker-container-actions
    fn check_local_docker_action_runs(&mut self, r: &ActionMetadataRuns, dir: &str, name: &str, pos: Pos) {
        if r.image.is_empty() {
            self.missing_runs_prop(pos, "image", "Docker", name, dir);
        } else if !is_image_on_docker_registry(&r.image) {
            self.check_runs_file_exists(&r.image, dir, "image", name, pos);
            if go_base(&r.image) != "Dockerfile" {
                let msg = format!(
                    "the local file {} referenced from \"image\" key must be named \"Dockerfile\" in {} action. the action is defined at {}",
                    go_quote(&r.image),
                    go_quote(name),
                    go_quote(&self.shown(dir))
                );
                self.base.report_id("invalid-local-action", pos, msg);
            }
        }
        self.check_runs_file_exists(&r.pre_entrypoint, dir, "pre-entrypoint", name, pos);
        self.check_runs_file_exists(&r.entrypoint, dir, "entrypoint", name, pos);
        self.check_runs_file_exists(&r.post_entrypoint, dir, "post-entrypoint", name, pos);
        self.check_invalid_runs_props(
            pos,
            r,
            "Docker",
            name,
            dir,
            &["main", "pre", "pre-if", "post", "post-if", "steps"],
        );
    }

    /// https://docs.github.com/en/actions/creating-actions/metadata-syntax-for-github-actions#runs-for-composite-actions
    fn check_local_composite_action_runs(&mut self, r: &ActionMetadataRuns, dir: &str, name: &str, pos: Pos) {
        if r.steps.is_none() {
            self.missing_runs_prop(pos, "steps", "Composite", name, dir);
        }
        self.check_invalid_runs_props(
            pos,
            r,
            "Composite",
            name,
            dir,
            &[
                "main",
                "pre",
                "pre-if",
                "post",
                "post-if",
                "image",
                "pre-entrypoint",
                "entrypoint",
                "post-entrypoint",
                "args",
            ],
        );
    }

    /// https://docs.github.com/en/actions/creating-actions/metadata-syntax-for-github-actions#runs-for-javascript-actions
    fn check_local_javascript_action_runs(&mut self, r: &ActionMetadataRuns, dir: &str, name: &str, pos: Pos) {
        if r.main.is_empty() {
            self.missing_runs_prop(pos, "main", "JavaScript", name, dir);
        } else {
            self.check_runs_file_exists(&r.main, dir, "main", name, pos);
        }

        self.check_runs_file_exists(&r.pre, dir, "pre", name, pos);
        if r.pre.is_empty() && !r.pre_if.is_empty() {
            let msg = format!(
                "\"pre\" is required when \"pre-if\" is specified in \"runs\" section in {} action. the action is defined at {}",
                go_quote(name),
                go_quote(&self.shown(dir))
            );
            self.base.report_id("invalid-local-action", pos, msg);
        }

        self.check_runs_file_exists(&r.post, dir, "post", name, pos);
        if r.post.is_empty() && !r.post_if.is_empty() {
            let msg = format!(
                "\"post\" is required when \"post-if\" is specified in \"runs\" section in {} action. the action is defined at {}",
                go_quote(name),
                go_quote(&self.shown(dir))
            );
            self.base.report_id("invalid-local-action", pos, msg);
        }

        self.check_invalid_runs_props(
            pos,
            r,
            "JavaScript",
            name,
            dir,
            &["steps", "image", "pre-entrypoint", "entrypoint", "post-entrypoint", "args", "env"],
        );
    }

    fn check_local_action_inputs(&mut self, meta: &ActionMetadata, pos: Pos) {
        for (_, i) in meta.inputs() {
            if i.deprecated && i.deprecation_message.is_empty() {
                let msg = format!(
                    "input {} is deprecated but \"deprecationMessage\" is empty in metadata of {} action at {}",
                    go_quote(&i.name),
                    go_quote(&meta.name),
                    go_quote(&self.shown(&meta.path()))
                );
                self.base.report_id("invalid-local-action", pos, msg);
            }
        }
    }

    /// https://docs.github.com/en/actions/creating-actions/metadata-syntax-for-github-actions#runs
    fn check_local_action_runs(&mut self, meta: &ActionMetadata, pos: Pos) {
        let r = &meta.runs;
        let (dir, name) = (meta.dir(), meta.name.as_str());
        match r.using.as_str() {
            "" => {
                let msg = format!(
                    "\"runs.using\" is missing in local action {} defined at {}",
                    go_quote(name),
                    go_quote(&self.shown(dir))
                );
                self.base.report_id("invalid-local-action", pos, msg);
            }
            "docker" => self.check_local_docker_action_runs(r, dir, name, pos),
            "composite" => self.check_local_composite_action_runs(r, dir, name, pos),
            "node20" | "node24" => self.check_local_javascript_action_runs(r, dir, name, pos),
            using => {
                let msg = format!(
                    "invalid runner name {} at runs.using in {} action defined at {}. valid runners are \"composite\", \"docker\", \"node20\", and \"node24\". see https://docs.github.com/en/actions/creating-actions/metadata-syntax-for-github-actions#runs",
                    go_quote(using),
                    go_quote(name),
                    go_quote(&self.shown(dir))
                );
                self.base.report_id("invalid-local-action", pos, msg);

                // Probably an invalid version of Node.js. Check it as a JavaScript action to find as many errors as
                // possible
                if using.starts_with("node") {
                    self.check_local_javascript_action_runs(r, dir, name, pos);
                }
            }
        }
    }

    /// `checkDockerAction`.
    /// https://docs.github.com/en/actions/learn-github-actions/workflow-syntax-for-github-actions#example-using-the-github-packages-container-registry
    fn check_docker_action(&mut self, r: &UsesRef, pos: Pos) {
        let uri = format!("docker://{}", r.image);

        if let Some(err) = go_url_parse_error(&uri) {
            let msg = format!("URI for Docker container {} is invalid: {err} (tag={})", go_quote(&uri), r.tag);
            self.base.report_id("invalid-uses", pos, msg);
        }

        if r.has_tag && r.tag.is_empty() {
            self.base.report_id(
                "invalid-uses",
                pos,
                format!("tag of Docker action should not be empty: {}", go_quote(&uri)),
            );
        }

        if let Some(msg) = unpinned_uses_message(self.base.config(), r, false) {
            self.base.report_id("unpinned-uses", pos, msg);
        }
    }

    /// `checkLocalActionMetadata`.
    /// https://docs.github.com/en/actions/creating-actions/metadata-syntax-for-github-actions
    fn check_local_action_metadata(&mut self, meta: &ActionMetadata, pos: Pos) {
        if meta.name.is_empty() {
            let msg = format!("name is required in action metadata {}", go_quote(&self.shown(&meta.path())));
            self.base.report_id("invalid-local-action", pos, msg);
        }
        if meta.description.is_empty() {
            let msg = format!(
                "description is required in metadata of {} action at {}",
                go_quote(&meta.name),
                go_quote(&self.shown(&meta.path()))
            );
            self.base.report_id("invalid-local-action", pos, msg);
        }
        let icon = &meta.branding.icon;
        if !icon.is_empty() && BRANDING_ICONS.binary_search(&go_to_lower(icon).as_str()).is_err() {
            let msg = format!(
                "incorrect icon name {} at branding.icon in metadata of {} action at {}. see the official document to know the exhaustive list of supported icons: https://docs.github.com/en/actions/creating-actions/metadata-syntax-for-github-actions#brandingicon",
                go_quote(icon),
                go_quote(&meta.name),
                go_quote(&self.shown(&meta.path()))
            );
            self.base.report_id("invalid-local-action", pos, msg);
        }
        let color = &meta.branding.color;
        if !color.is_empty() && BRANDING_COLORS.binary_search(&go_to_lower(color).as_str()).is_err() {
            let msg = format!(
                "incorrect color {} at branding.icon in metadata of {} action at {}. see the official document to know the exhaustive list of supported colors: https://docs.github.com/en/actions/creating-actions/metadata-syntax-for-github-actions#brandingcolor",
                go_quote(color),
                go_quote(&meta.name),
                go_quote(&self.shown(&meta.path()))
            );
            self.base.report_id("invalid-local-action", pos, msg);
        }
        self.check_local_action_inputs(meta, pos);
        self.check_local_action_runs(meta, pos);
    }

    /// `checkLocalAction`.
    /// https://docs.github.com/en/actions/learn-github-actions/workflow-syntax-for-github-actions#example-using-action-in-the-same-repository-as-the-workflow
    fn check_local_action(&mut self, spec: &str, exec: &ExecAction, pos: Pos) {
        let problem = self_repository_problem(spec);
        if !problem.is_empty() {
            self.base.report_id("invalid-local-action", pos, problem);
            return;
        }
        let meta = match self.cache.lookup(spec) {
            Ok(m) => m,
            Err(e) => {
                self.report_once(|r| r.base.report_id("invalid-local-action", pos, e));
                return;
            }
        };
        let Some(meta) = meta else {
            self.check_self_repository_action_exists(spec, pos);
            return;
        };

        if self.base.debug_enabled() {
            self.base.debug(&format!(
                "Checking metadata of {} action {} at {}",
                meta.runs.using,
                go_quote(&meta.name),
                go_quote(spec)
            ));
        }
        self.report_once(|r| r.check_local_action_metadata(&meta, pos));

        let inputs = local_inputs(&meta);
        self.check_action(&inputs, exec, pos, &format!("{} defined at {}", go_quote(&meta.name), go_quote(spec)));
    }

    /// `checkSelfRepositoryActionExists`: a `$/path` reference of an action which the repository does not have.
    /// Unlike `./path`, which is looked up in the workspace at run time (where an earlier step can have put the
    /// action), `$/` refers to the repository at the commit that runs the workflow, so a directory without
    /// action.yml is a certain failure. Nothing is reported when the repository is not known (standard input), or
    /// when the path is in a submodule, whose files are not part of the commit.
    fn check_self_repository_action_exists(&mut self, spec: &str, pos: Pos) {
        let Some(rel) = spec.strip_prefix(SELF_REPOSITORY_USES_PREFIX) else { return };
        let Some(root) = self.cache.root() else { return };
        if root.is_empty() || in_submodule(root, rel) {
            return;
        }
        let c = gopath::slash_clean(rel);
        let dir = if c == "." { "./".to_string() } else { format!("./{c}") };
        let msg = format!(
            "{} does not refer to an action: the repository has no action.yml or action.yaml in {}. a self-repository reference is resolved at the commit that runs the workflow, so the action must be in the repository",
            go_quote(spec),
            go_quote(&dir)
        );
        self.base.report_id("invalid-local-action", pos, msg);
    }

    /// `shown`: the path of a file or directory of the project as the message shows it: relative to the root of the
    /// project with a leading "./", the way a workflow refers to a local action, so that the message is the same on
    /// every machine. A path outside the project stays as it is.
    fn shown(&self, p: &str) -> String {
        match self.cache.root() {
            Some(root) => shown_in(root, p),
            None => p.to_string(),
        }
    }

    /// `reportOnce`: runs `report` and flags the findings it reported as findings about the action, not about this
    /// use of it: the linter keeps only the first of the findings which every use reports.
    fn report_once(&mut self, report: impl FnOnce(&mut Self)) {
        let n = self.base.errs().len();
        report(self);
        let new = self.base.errs()[n..].to_vec();
        self.shared.extend(new);
    }

    /// `checkAction`: the inputs of the step against the inputs of the action.
    fn check_action(&mut self, inputs: &[InputSpec<'_>], exec: &ExecAction, pos: Pos, describe: &str) {
        let find = |id: &str| inputs.iter().find(|i| i.id == id);
        // The inputs of the step are defined by the action
        for (id, i) in exec.inputs.iter().flat_map(|m| m.iter()) {
            match find(id) {
                None => {
                    let names: Vec<&str> = inputs.iter().map(|i| i.name).collect();
                    let msg = format!(
                        "input {} is not defined in action {describe}. available inputs are {}",
                        go_quote(&i.name.value),
                        sorted_quotes(&names)
                    );
                    self.base.report_id("unknown-action-input", i.name.pos, msg);
                }
                // A required input cannot be avoided, so it is not reported (though it should not happen)
                Some(m) if m.deprecated && !m.required => {
                    let mut msg =
                        format!("avoid using deprecated input {} in action {describe}", go_quote(&i.name.value));
                    let d = RE_NEWLINE_WITH_INDENT.replace_all(m.deprecation_message.trim_end_matches(['.', ' ']), " ");
                    if !d.is_empty() {
                        msg += ": ";
                        msg += &d;
                    }
                    self.base.report_id("deprecated-action-input", i.name.pos, msg);
                }
                Some(_) => {}
            }
        }

        // The required inputs are given. They may be in a "with:" which is an expression (or a ${{ insert }} key)
        if exec.inputs_unknown() {
            return;
        }
        for i in inputs {
            if i.required && !exec.inputs.as_ref().is_some_and(|m| m.contains_key(i.id)) {
                let names: Vec<&str> = inputs.iter().filter(|i| i.required).map(|i| i.name).collect();
                let msg = format!(
                    "missing input {} which is required by action {describe}. all required inputs are {}",
                    go_quote(i.name),
                    sorted_quotes(&names)
                );
                self.base.report_id("missing-action-input", pos, msg);
            }
        }
    }
}

/// `shown` for the root of the project: the path relative to the root with `/` and a leading "./", or the path as
/// it is when it is outside the project.
fn shown_in(root: &str, p: &str) -> String {
    if p.is_empty() {
        return p.to_string();
    }
    match gopath::rel_slash_inside(&gopath::abs(root), &gopath::abs(p)) {
        Some(rel) if rel == "." => "./".to_string(),
        Some(rel) => format!("./{rel}"),
        None => p.to_string(),
    }
}

/// `filepath.Base`.
fn go_base(p: &str) -> &str {
    if p.is_empty() {
        return ".";
    }
    let t = p.trim_end_matches('/');
    if t.is_empty() {
        return "/";
    }
    t.rsplit('/').next().unwrap_or(t)
}

/// `inSubmodule`: the path (relative to the root of the repository) is in a submodule listed in .gitmodules.
fn in_submodule(root: &str, rel: &str) -> bool {
    let Ok(b) = std::fs::read(gopath::join(&[root, ".gitmodules"])) else { return false };
    // path.Clean: the paths of .gitmodules and of `$/` use `/` on every platform
    let rel = gopath::slash_clean(rel);
    String::from_utf8_lossy(&b).split('\n').any(|l| {
        let Some((k, v)) = l.trim().split_once('=') else { return false };
        if k.trim() != "path" {
            return false;
        }
        let p = gopath::slash_clean(v.trim());
        rel == p || rel.starts_with(&format!("{p}/"))
    })
}

/// The error of Go's `url.Parse` for a URL with a scheme and an authority (`docker://...`), as `err.Error()` prints
/// it: `parse "<url>": <problem>`, or `None` when Go parses the URL. The IP literal of a host (`[::1]`) is checked
/// for its brackets and port, not as an address.
fn go_url_parse_error(raw: &str) -> Option<String> {
    let problem = url_problem(raw)?;
    Some(format!("parse {}: {problem}", go_quote(raw)))
}

fn url_problem(raw: &str) -> Option<String> {
    if raw.bytes().any(|b| b < 0x20 || b == 0x7f) {
        return Some("net/url: invalid control character in URL".to_string());
    }
    let (u, frag) = match raw.split_once('#') {
        Some((u, f)) => (u, Some(f)),
        None => (raw, None),
    };
    // getScheme: the value of a `uses:` here always starts with "docker:"
    let rest = u.split_once(':').map_or("", |(_, r)| r);
    let rest = if rest.ends_with('?') && rest.matches('?').count() == 1 {
        &rest[..rest.len() - 1]
    } else {
        rest.split_once('?').map_or(rest, |(r, _)| r)
    };
    let mut path = rest;
    if let Some(a) = rest.strip_prefix("//") {
        let (authority, p) = match a.find('/') {
            Some(i) => (&a[..i], &a[i..]),
            None => (a, ""),
        };
        path = p;
        let (userinfo, host) = match authority.rfind('@') {
            Some(i) => (Some(&authority[..i]), &authority[i + 1..]),
            None => (None, authority),
        };
        if let Some(e) = host_problem(host) {
            return Some(e);
        }
        if let Some(ui) = userinfo {
            let valid = ui.chars().all(|c| {
                c.is_ascii_alphanumeric()
                    || matches!(
                        c,
                        '-' | '.'
                            | '_'
                            | ':'
                            | '~'
                            | '!'
                            | '$'
                            | '&'
                            | '\''
                            | '('
                            | ')'
                            | '*'
                            | '+'
                            | ','
                            | ';'
                            | '='
                            | '%'
                            | '@'
                    )
            });
            if !valid {
                return Some("net/url: invalid userinfo".to_string());
            }
            for part in ui.splitn(2, ':') {
                if let Some(e) = escape_problem(part, false) {
                    return Some(e);
                }
            }
        }
    }
    if let Some(e) = escape_problem(path, false) {
        return Some(e);
    }
    frag.and_then(|f| escape_problem(f, false))
}

/// `parseHost` with the scheme "docker".
fn host_problem(host: &str) -> Option<String> {
    let mut check = host;
    match host.rfind('[') {
        Some(i) if i > 0 => return Some("invalid IP-literal".to_string()),
        Some(_) => {
            let Some(close) = host.rfind(']') else { return Some("missing ']' in host".to_string()) };
            let port = &host[close + 1..];
            if !valid_optional_port(port) {
                return Some(format!("invalid port {} after host", go_quote(port)));
            }
            if let Some(e) = escape_problem(port, true) {
                return Some(e);
            }
            check = &host[1..close];
            // a zone (`%25en0`) is not checked like a host
            if let Some(z) = check.find("%25") {
                check = &check[..z];
            }
        }
        None => {
            if let Some(i) = host.rfind(':') {
                let port = &host[i..];
                if !valid_optional_port(port) {
                    return Some(format!("invalid port {} after host", go_quote(port)));
                }
            }
        }
    }
    escape_problem(check, true)
}

fn valid_optional_port(port: &str) -> bool {
    port.is_empty() || port.strip_prefix(':').is_some_and(|p| p.bytes().all(|b| b.is_ascii_digit()))
}

/// The errors of Go's `unescape`: a `%` not followed by two hex digits, and in a host a `%`-escaped ASCII byte or
/// a character which a host cannot have.
fn escape_problem(s: &str, host: bool) -> Option<String> {
    let b = s.as_bytes();
    let mut i = 0;
    while i < b.len() {
        match b[i] {
            b'%' => {
                if i + 2 >= b.len() || !b[i + 1].is_ascii_hexdigit() || !b[i + 2].is_ascii_hexdigit() {
                    let end = (i + 3).min(b.len());
                    return Some(format!("invalid URL escape {}", go_quote(&String::from_utf8_lossy(&b[i..end]))));
                }
                let hi = (b[i + 1] as char).to_digit(16).unwrap_or(0);
                if host && hi < 8 && &s[i..i + 3] != "%25" {
                    return Some(format!("invalid URL escape {}", go_quote(&s[i..i + 3])));
                }
                i += 3;
            }
            c => {
                if host && c < 0x80 && !host_byte(c) {
                    return Some(format!(
                        "invalid character {} in host name",
                        go_quote(&String::from_utf8_lossy(&b[i..i + 1]))
                    ));
                }
                i += 1;
            }
        }
    }
    None
}

/// The bytes a host may have unescaped (`shouldEscape(c, encodeHost)` is false).
fn host_byte(c: u8) -> bool {
    c.is_ascii_alphanumeric()
        || matches!(
            c,
            b'!' | b'$'
                | b'&'
                | b'\''
                | b'('
                | b')'
                | b'*'
                | b'+'
                | b','
                | b';'
                | b'='
                | b':'
                | b'['
                | b']'
                | b'<'
                | b'>'
                | b'"'
                | b'-'
                | b'_'
                | b'.'
                | b'~'
        )
}

impl Pass for RuleAction {
    fn visit_workflow_pre(&mut self, n: &Workflow) -> VisitResult {
        self.comments = Some(n.comments.clone());
        Ok(())
    }

    fn visit_step(&mut self, n: &Step) -> VisitResult {
        let Some(Exec::Action(e)) = &n.exec else { return Ok(()) };
        let Some(uses) = &e.uses else { return Ok(()) };
        if uses.contains_expression() {
            // A value made with an expression cannot be parsed
            return Ok(());
        }
        let spec = uses.value.as_str();
        let pos = uses.pos;
        if config_or_default(self.base.config()).allows_url_uses() && is_url_uses(spec) {
            self.check_url_action(spec, pos);
            return Ok(());
        }
        let r = UsesRef::parse(spec);
        if r.kind == UsesKind::Local {
            // Relative to the root of the repository
            self.check_local_action(spec, e, pos);
        } else if r.kind == UsesKind::Docker || spec.starts_with("docker://") {
            // UsesRef::parse reports "docker://" without an image as invalid. It is still a Docker reference and
            // was never reported as a malformed repository action
            self.check_docker_action(&r, pos);
        } else {
            self.check_repo_action(&r, e, pos);
        }
        Ok(())
    }
}

impl Rule for RuleAction {
    fn base(&self) -> &RuleBase {
        &self.base
    }
    fn base_mut(&mut self) -> &mut RuleBase {
        &mut self.base
    }
    /// `sharedErrs`: the findings which describe an action and not the use of it.
    fn shared_errs(&self) -> Vec<Error> {
        self.shared.clone()
    }
}

/// The factory of the rule, which `rule::PORTED` lists.
pub static FACTORY: RuleFactory = RuleFactory {
    name: "action",
    ids: &[
        "deprecated-action-input",
        "invalid-local-action",
        "invalid-uses",
        "missing-action-input",
        "outdated-action-runner",
        "unknown-action-input",
        "unpinned-uses",
    ],
    action: ActionScope::Applies,
    action_except: &[],
    new: |env| {
        let mut r = RuleAction::new(env.local_actions.clone());
        r.lock = WorkflowLock::of(env);
        r.online = env.online.clone();
        vec![Box::new(r)]
    },
};

#[cfg(test)]
mod tests;
