//! The port of rule_unpinned_images.go and rule_unpinned_images_scripts.go: the container images of `container:`,
//! `services:`, the `image` of a Docker action and the images of `docker run`, `docker create` and `docker pull` in a
//! script, which are not pinned by a digest. Docker images in `uses: docker://...` are checked by unpinned-uses.

use std::collections::{BTreeMap, HashSet};
use std::sync::{LazyLock, OnceLock};

use jactionlint_config::Config;
use jactionlint_core::gofmt::{go_quote, go_to_lower};
use jactionlint_workflow::ast::{
    Container, Exec, ExecAction, Job, Pos, RawYamlValue, Step, Workflow, contains_expression, walk_steps,
};
use jactionlint_workflow::uses::{UsesKind, UsesRef, is_hex};
use regex::Regex;

use crate::pass::{Pass, VisitResult};
use crate::rule::{ActionScope, Rule, RuleBase, RuleFactory};
use crate::rules::docker_cli::{docker_images_of, local_images_of};
use crate::rules::image_ref::{ImagePolicy, image_policy_for, image_ref_parts, normalized_image_name};
use crate::support::run_context::RunContext;

const ID: &str = "unpinned-images";

/// `matrixImageRegex`: an image which is the value of one matrix variable.
static MATRIX_IMAGE_RE: LazyLock<Regex> =
    LazyLock::new(|| Regex::new(r"^\$\{\{\s*matrix((?:\.[A-Za-z0-9_-]+)+)\s*\}\}$").unwrap());

/// `imageExprRegex`: the expressions of an image, capturing what is inside of them.
static IMAGE_EXPR_RE: LazyLock<Regex> = LazyLock::new(|| Regex::new(r"\$\{\{(.*?)\}\}").unwrap());

/// `matrixImageRefRegex`: the matrix references an image can be built from: `matrix.name` and `matrix.name.key`.
static MATRIX_IMAGE_REF_RE: LazyLock<Regex> = LazyLock::new(|| Regex::new(r"^matrix((?:\.[A-Za-z0-9_-]+)+)$").unwrap());

/// `maxMatrixImages`: more combinations than this are not expanded.
const MAX_MATRIX_IMAGES: usize = 64;

/// `buildPushActions`: docker/build-push-action and its drop-in replacements, whose "tags" name the images they
/// build.
const BUILD_PUSH_ACTIONS: &[&str] = &[
    "docker/build-push-action",
    "depot/build-push-action",
    "useblacksmith/build-push-action",
    "warpbuilds/build-push-action",
];

/// The configuration of a rule without one: the default configuration, as a nil `*Config` of v2.
pub(crate) fn config_or_default(cfg: Option<&Config>) -> &Config {
    static DEFAULT: OnceLock<Config> = OnceLock::new();
    cfg.unwrap_or_else(|| DEFAULT.get_or_init(Config::default))
}

/// `RuleUnpinnedImages`: reports the container images which are not pinned by a digest. An image without a tag, or
/// with the tag "latest", is the worst case: the registry decides what runs. A tag other than "latest" is mutable
/// too, so it is reported unless the "require-digest" option is turned off. An image given as `${{ matrix.name }}`
/// is checked at the values the matrix writes for that name.
pub struct RuleUnpinnedImages {
    base: RuleBase,
    ctx: RunContext,
    /// The images that the steps of the job build or tag, and whether they also load images some other way (see
    /// `local_images_of`). v2 works them out when the first image of a script of the job is found; the port reads the
    /// job when it enters it, which gives the same result.
    local: Vec<String>,
    local_unknown: bool,
}

impl Default for RuleUnpinnedImages {
    fn default() -> RuleUnpinnedImages {
        RuleUnpinnedImages::new()
    }
}

impl RuleUnpinnedImages {
    pub fn new() -> RuleUnpinnedImages {
        RuleUnpinnedImages {
            base: RuleBase::new(
                "unpinned-images",
                "Checks that the container images of \"container:\" and \"services:\" are pinned by a digest",
            ),
            ctx: RunContext::default(),
            local: Vec::new(),
            local_unknown: false,
        }
    }

    fn enabled(&self) -> bool {
        config_or_default(self.base.config()).rule_enabled(ID)
    }

    fn check_container(&mut self, job: &Job, c: Option<&Container>, subject: &dyn Fn(&str) -> String) {
        let Some(img) = c.and_then(|c| c.image.as_ref()) else { return };
        if img.value.is_empty() {
            return;
        }
        if !img.contains_expression() {
            self.check_image(&img.value, img.pos, subject);
            return;
        }
        let v = img.value.trim();
        // An image taken from the matrix is checked where the matrix writes it
        if let Some(m) = MATRIX_IMAGE_RE.captures(v) {
            let (values, complete) = matrix_strings(job, &m[1]);
            for (s, pos) in &values {
                self.check_image(s, *pos, subject);
            }
            if !complete && self.base.pedantic(ID) {
                // some value is only known when the workflow runs
                self.base.report_id(ID, img.pos, format!("{} comes from an expression, so whether it is pinned by a digest is only known when the workflow runs. make the value end with a digest like \"image:tag@sha256:{{digest}}\"", subject(v)));
            }
            return;
        }
        // An image which is made of text and matrix values (`postgres:${{ matrix.postgres }}`) is checked for each
        // combination of the values, at the image
        if let Some(images) = matrix_images(job, v) {
            let mut reported = HashSet::new();
            for i in images {
                if reported.insert(i.clone()) {
                    self.check_image(&i, img.pos, subject);
                }
            }
            return;
        }
        // Any other expression is a value which is only known when the workflow runs. A digest is the last part of an
        // image, so when the text after the last expression is written out and holds no digest, no value of the
        // expression can make the image pinned. When the image ends with an expression, it may be the digest.
        let end = v.rfind("}}").map_or(1, |i| i + 2);
        let tail = &v[end..];
        if go_to_lower(v).contains("@sha256:") {
            // pinned, or at least written as a digest
        } else if !tail.is_empty() {
            self.base.report_id(ID, img.pos, format!("{} is not pinned by a digest: it ends with {} after the expression, so no value of the expression can add the digest. pin it to a digest like \"image:tag@sha256:{{digest}}\"", subject(v), go_quote(tail)));
        } else if self.base.pedantic(ID) {
            self.base.report_id(ID, img.pos, format!("{} comes from an expression, so whether it is pinned by a digest is only known when the workflow runs. make the value end with a digest like \"image:tag@sha256:{{digest}}\"", subject(v)));
        }
    }

    fn check_image(&mut self, img: &str, pos: Pos, subject: &dyn Fn(&str) -> String) {
        let cfg = config_or_default(self.base.config());
        let require_digest = cfg.rule_option_bool(ID, "require-digest").unwrap_or(true);
        // The policy of the most specific pattern of "policies" which matches the image wins over require-digest
        let fallback = if require_digest { ImagePolicy::HashPin } else { ImagePolicy::TagPin };
        let policies: BTreeMap<String, String> = cfg.rule_option_string_map(ID, "policies").unwrap_or_default();
        let policy = image_policy_for(&policies, img, fallback);
        if policy == ImagePolicy::Any {
            return;
        }

        let what = subject(img);
        let r = UsesRef::parse(&format!("docker://{img}"));
        if r.kind != UsesKind::Docker || has_image_digest(&r.digest) {
            return;
        }

        // The fix which pins the image to its digest is attached by the linter (`attachImageFixes`, in
        // `linter::image_pin`), after the ignores
        let msg = if !r.digest.is_empty() {
            format!(
                "{what} has the digest {}, which is not a valid sha256 digest like \"sha256:{{64 hex digits}}\"",
                go_quote(&r.digest)
            )
        } else if !r.has_tag {
            format!(
                "{what} has no tag, so the registry decides which image is pulled (\"latest\"). pin it to a digest like \"{}@sha256:{{digest}}\"",
                r.image
            )
        } else if r.tag == "latest" {
            format!(
                "{what} uses the tag \"latest\", which changes whenever the registry is updated. pin it to a digest like \"{}@sha256:{{digest}}\"",
                r.image
            )
        } else if policy == ImagePolicy::HashPin {
            format!(
                "{what} is pinned by a tag, which can be moved to another image. pin it to a digest like \"{}:{}@sha256:{{digest}}\"",
                r.image, r.tag
            )
        } else {
            return;
        };
        self.base.report_id(ID, pos, msg);
    }

    /// `collectLocalImages`: the images that the steps of the job build, tag or load: an image built there is not one
    /// of a registry, and the registry cannot pin it. Each job runs on a runner of its own, so an image which another
    /// job builds or loads is not there.
    fn collect_local_images(&mut self, job: &Job) {
        let mut local = Vec::new();
        let mut unknown = false;
        walk_steps(job.steps.as_deref().unwrap_or_default(), &mut |st: &Step| match &st.exec {
            Some(Exec::Run(e)) => {
                if let Some(a) = self.ctx.script(Some(e)) {
                    let (names, u) = local_images_of(&a.script);
                    local.extend(names);
                    unknown = unknown || u;
                }
            }
            Some(Exec::Action(e)) => {
                let Some(uses) = &e.uses else { return };
                let name = go_to_lower(&UsesRef::parse(&uses.value).canonical_name());
                if BUILD_PUSH_ACTIONS.contains(&name.as_str()) {
                    // the tags it builds ("tags:", multi-line or separated by commas) are local images
                    add_image_list(&mut local, e, "tags");
                } else if name == "docker/metadata-action" {
                    // its "tags" are rules for the tags of the images; "images" names the images it is for
                    add_image_list(&mut local, e, "images");
                } else if name == "docker/bake-action" || name == "docker/load-action" {
                    unknown = true;
                }
            }
            _ => {}
        });
        self.local = local;
        self.local_unknown = unknown;
    }

    /// `isLocalImage`: the image is one of the images that the job builds: the same literal name, whatever the tag.
    fn is_local_image(&self, r: &str) -> bool {
        let name = normalized_image_name(image_ref_parts(r).0);
        self.local.iter().any(|l| {
            let n = image_ref_parts(l).0;
            is_literal_image_name(n) && normalized_image_name(n) == name
        })
    }
}

/// `isLiteralImageName`: the name of an image is plain text: no expression, variable, substitution or glob.
fn is_literal_image_name(n: &str) -> bool {
    !n.is_empty() && !n.contains(['$', '{', '}', '*', '?', '`', '(', ')', '\\', '"', '\'', ' ', '\t'])
}

/// `addImageList`: the names of a list input (lines or commas) of an action.
fn add_image_list(local: &mut Vec<String>, e: &ExecAction, input: &str) {
    if let Some(i) = e.inputs.as_ref().and_then(|m| m.get(input)) {
        local.extend(i.value.value.split(['\n', ',', ' ']).filter(|s| !s.is_empty()).map(str::to_string));
    }
}

/// `hasImageDigest`: the digest of an image reference is a content digest.
fn has_image_digest(d: &str) -> bool {
    let d = go_to_lower(d);
    let Some((algo, hex)) = d.split_once(':') else { return false };
    if !is_hex(hex) {
        return false;
    }
    match algo {
        "sha256" => hex.len() == 64,
        "sha512" => hex.len() == 128,
        _ => false,
    }
}

/// `matrixStrings`: the string values that the matrix of the job has for the reference (`.name` or `.name.key`),
/// each with its position. A value which is not a plain string is left out, and `complete` is false then. It is false
/// too when the matrix is an expression or has no value for the name.
fn matrix_strings(job: &Job, r: &str) -> (Vec<(String, Pos)>, bool) {
    let Some(matrix) = job.strategy.as_ref().and_then(|s| s.matrix.as_ref()) else { return (Vec::new(), false) };
    if matrix.expression.is_some() {
        return (Vec::new(), false);
    }
    let lower = go_to_lower(r.strip_prefix('.').unwrap_or(r));
    let path: Vec<&str> = lower.split('.').collect();
    let mut values: Vec<&RawYamlValue> = Vec::new();
    if let Some(row) = matrix.rows.as_ref().and_then(|m| m.get(path[0])) {
        if row.expression.is_some() {
            return (Vec::new(), false);
        }
        values.extend(&row.values);
    }
    if let Some(inc) = &matrix.include {
        for comb in &inc.combinations {
            if let Some(a) = comb.assigns.as_ref().and_then(|m| m.get(path[0])) {
                values.push(&a.value);
            }
        }
    }
    let mut complete = !values.is_empty();
    let mut out = Vec::new();
    for v in values {
        let mut v = Some(v);
        for key in &path[1..] {
            v = match v {
                Some(RawYamlValue::Object { props, .. }) => props.get(*key),
                _ => None,
            };
        }
        if let Some(RawYamlValue::Object { props, .. }) = v {
            // `container: ${{ matrix.container }}` where the matrix writes the whole container: check its image
            v = props.get("image");
        }
        match v {
            Some(RawYamlValue::String { value, pos, .. }) if !value.is_empty() && !contains_expression(value) => {
                out.push((value.clone(), *pos))
            }
            _ => complete = false,
        }
    }
    (out, complete)
}

/// `matrixImages`: the images that an image written as text and matrix references can be, one for each combination
/// of values. `None` when some expression is not a plain matrix reference or has a value which is not known.
pub(crate) fn matrix_images(job: &Job, img: &str) -> Option<Vec<String>> {
    let mut images = vec![String::new()];
    let mut last = 0;
    let mut any = false;
    for caps in IMAGE_EXPR_RE.captures_iter(img) {
        any = true;
        let whole = caps.get(0)?;
        let inner = caps.get(1)?.as_str().trim();
        let m = MATRIX_IMAGE_REF_RE.captures(inner)?;
        let (values, complete) = matrix_strings(job, &m[1]);
        if !complete {
            return None;
        }
        let mut next = Vec::new();
        for prefix in &images {
            for (v, _) in &values {
                next.push(format!("{prefix}{}{v}", &img[last..whole.start()]));
            }
        }
        if next.len() > MAX_MATRIX_IMAGES {
            return None;
        }
        images = next;
        last = whole.end();
    }
    if !any {
        return None;
    }
    for i in images.iter_mut() {
        i.push_str(&img[last..]);
    }
    Some(images)
}

impl Pass for RuleUnpinnedImages {
    /// Checks the "image" of a Docker action (action.yml), which is a registry image when it starts with "docker://"
    /// and a Dockerfile otherwise.
    fn visit_workflow_pre(&mut self, n: &Workflow) -> VisitResult {
        self.ctx.enter_workflow(n);
        let Some(img) = n.action.as_ref().and_then(|a| a.runs.as_ref()).and_then(|r| r.image.as_ref()) else {
            return Ok(());
        };
        if !self.enabled() {
            return Ok(());
        }
        if let Some(r) = img.value.strip_prefix("docker://") {
            self.check_image(r, img.pos, &|i| format!("image {} of this Docker action", go_quote(i)));
        }
        Ok(())
    }

    fn visit_job_pre(&mut self, n: &Job) -> VisitResult {
        self.ctx.enter_job(n);
        self.local.clear();
        self.local_unknown = false;
        if !self.enabled() {
            return Ok(());
        }
        self.collect_local_images(n);
        self.check_container(n, n.container.as_ref(), &|i| format!("container image {}", go_quote(i)));
        let Some(services) = n.services.as_ref().and_then(|s| s.value.as_ref()) else { return Ok(()) };
        let mut ids: Vec<&String> = services.keys().collect();
        ids.sort();
        for id in ids {
            let s = &services[id];
            self.check_container(n, Some(&s.container), &|i| {
                format!("image {} of service {}", go_quote(i), go_quote(id))
            });
        }
        Ok(())
    }

    fn visit_job_post(&mut self, _n: &Job) -> VisitResult {
        self.ctx.leave_job();
        Ok(())
    }

    /// Checks the images that `docker run`, `docker create` and `docker pull` (also of podman) use in a script.
    fn visit_step(&mut self, n: &Step) -> VisitResult {
        let Some(Exec::Run(run)) = &n.exec else { return Ok(()) };
        if !self.enabled() {
            return Ok(());
        }
        let Some(a) = self.ctx.script(Some(run)) else { return Ok(()) };
        for c in &a.script.commands {
            let Some(img) = docker_images_of(c) else { continue };
            if self.local_unknown || self.is_local_image(&img.reference) {
                continue;
            }
            let pos = a.pos(img.word.loc.offset);
            let command = img.command.clone();
            self.check_image(&img.reference, pos, &|i| {
                format!("image {} of {} in this script", go_quote(i), go_quote(&command))
            });
        }
        Ok(())
    }
}

impl Rule for RuleUnpinnedImages {
    fn base(&self) -> &RuleBase {
        &self.base
    }
    fn base_mut(&mut self) -> &mut RuleBase {
        &mut self.base
    }
}

/// The factory of the rule, which `rule::PORTED` lists.
pub static FACTORY: RuleFactory = RuleFactory {
    name: "unpinned-images",
    ids: &[ID],
    action: ActionScope::Applies,
    action_except: &[],
    new: |_env| vec![Box::new(RuleUnpinnedImages::new())],
};

#[cfg(test)]
mod tests;
