//! online_image_pin.go: the fix which pins an image to the digest that its tag has in the registry.

use jactionlint_core::gofmt::go_quote;
use jactionlint_core::{Error, Fix, NoFix, NoFixCode, TextEdit};
use jactionlint_github::session::parse_registry_image;
use jactionlint_github::{OnlineSession, Sentinel};
use jactionlint_rules::support::pin_fix::{PinFixError, judgment_err, no_fix_of, shape_err};
use jactionlint_rules::support::scan::{line_starts, scan_value};
use jactionlint_workflow::uses::{UsesKind, UsesRef};

use super::Linter;

impl Linter {
    /// `attachImageFixes`: gives the "unpinned-images" findings, and the "unpinned-uses" findings of `docker://`
    /// images, the fix which pins the image to the digest that its tag has in the registry:
    ///
    /// ```text
    /// image: postgres:16
    /// image: postgres:16@sha256:...
    /// ```
    ///
    /// It is the format Renovate writes and reads. The fix needs the registry, so it exists only with the online
    /// checks (`sess`), and it is unsafe: the image behind a tag moves, and the digest is the one of today. It is also
    /// what runs today (`docker pull` of the tag resolves to the same digest), so the fix pins what runs now; it never
    /// updates a pin to a newer image. An image without a tag is the tag "latest", as for Docker, and gets
    /// `image:latest@sha256:...`. Docker Hub and ghcr.io are asked, other registries are not (the finding says so).
    pub(crate) fn attach_image_fixes(&self, sess: Option<&OnlineSession>, src: &[u8], errs: &mut [Error]) {
        let mut starts: Option<Vec<usize>> = None;
        for e in errs.iter_mut() {
            if (e.id != "unpinned-images" && e.id != "unpinned-uses") || e.fix.is_some() || e.line == 0 || e.column == 0
            {
                continue;
            }
            let starts = starts.get_or_insert_with(|| line_starts(src));
            if e.line > starts.len() {
                continue;
            }
            if e.message.contains(" in this script") {
                // The image of a command in a script: the quoting of the shell and of YAML around it is not edited
                e.no_fix = Some(NoFix {
                    code: NoFixCode::NeedsJudgment,
                    reason: "the image is in a script: write the digest after its tag by hand, like \"image:tag@sha256:{digest}\"".to_string(),
                    option: String::new(),
                });
                continue;
            }
            match image_fix(sess, src, starts[e.line - 1], e.column, e.id == "unpinned-uses") {
                Ok(fix) => {
                    e.fix = Some(fix);
                    e.no_fix = None;
                }
                // A tag of an action: the pin fix is the one to ask
                Err(PinFixError::NotAnImage) if e.id == "unpinned-uses" => {}
                Err(err) => {
                    self.debug(&format!("No fix for the image at line {}: {err}", e.line));
                    e.no_fix = Some(no_fix_of(&err));
                }
            }
        }
    }
}

/// `imageFix`: the fix for the image whose value starts at the column (1-based, in characters) of the line which
/// starts at `line_start`. With `uses` the value is a `uses:` and must start with "docker://".
pub fn image_fix(
    sess: Option<&OnlineSession>,
    src: &[u8],
    line_start: usize,
    col: usize,
    uses: bool,
) -> Result<Fix, PinFixError> {
    let v = scan_value(src, line_start, col)?;
    if uses && !v.text.starts_with("docker://") {
        return Err(PinFixError::NotAnImage);
    }
    let img = v.text.strip_prefix("docker://").unwrap_or(&v.text);
    if img.contains("${{") {
        return Err(shape_err(format!(
            "the image {} comes from an expression, which is only known when the workflow runs",
            go_quote(img)
        )));
    }
    let rest = String::from_utf8_lossy(&v.line[v.token_end..]);
    let rest = rest.trim();
    if !rest.is_empty() && !rest.starts_with('#') {
        return Err(shape_err("the line has other content after the image"));
    }
    let r = UsesRef::parse(&format!("docker://{img}"));
    if r.kind != UsesKind::Docker {
        return Err(shape_err(format!("{} is not an image", go_quote(img))));
    }
    if !r.digest.is_empty() {
        return Err(judgment_err(format!(
            "the image has the digest {}, which is not a valid sha256 digest: fix it by hand",
            go_quote(&r.digest)
        )));
    }
    let tag = if !r.has_tag {
        "latest" // What Docker pulls for an image without a tag
    } else if r.tag.is_empty() {
        return Err(shape_err("the tag of the image is empty"));
    } else {
        r.tag.as_str()
    };
    let reg = parse_registry_image(&r.image).map_err(|reason| {
        judgment_err(format!(
            "{reason}. pin the image with a digest from your registry, like \"image:tag@sha256:{{digest}}\""
        ))
    })?;
    let Some(sess) = sess else {
        return Err(PinFixError::new(
            NoFixCode::OnlineRequired,
            "pinning an image needs its registry to resolve the tag, run with --online to enable the fix",
        ));
    };
    let digest = match sess.image_digest(&reg, tag) {
        Ok(d) => d,
        Err(err) if err.is(Sentinel::ImageNotFound) => {
            return Err(judgment_err(format!(
                "the registry {} has no image {}:{tag}, or it is private: pin it by hand",
                reg.registry, r.image
            )));
        }
        Err(err) if err.is(Sentinel::ImagesOffline) => {
            return Err(PinFixError::with_err(
                NoFixCode::OnlineRequired,
                "pinning an image needs a lookup in its registry, which --online=cache does not make (a digest is not kept in the cache because a tag moves): run with --online to enable the fix",
                err,
            ));
        }
        Err(err) => {
            return Err(PinFixError::with_err(
                NoFixCode::LookupFailed,
                format!("pinning the image needs {} to resolve the tag and the lookup failed: {err}", reg.registry),
                err,
            ));
        }
    };
    let mut add = format!("@{digest}");
    if !r.has_tag {
        add = format!(":latest{add}");
    }
    let at = line_start + v.value_end;
    Ok(Fix {
        description: format!(
            "Pin {}:{tag} to {}, the digest the tag has in {} today. Unsafe: the image behind a tag moves, and the digest is the image of this moment",
            r.image,
            digest.get(..19).unwrap_or(&digest),
            reg.registry
        ),
        unsafe_: true,
        edits: vec![TextEdit { start: at, end: at, new_text: add }],
    })
}
