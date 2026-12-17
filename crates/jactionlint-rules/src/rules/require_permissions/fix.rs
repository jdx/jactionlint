//! The fix of missing-permissions (fix_permissions.go and fix_permissions_table.go): it adds "permissions: contents:
//! read" to the workflow, and to a job whose actions need more the scopes which the table of
//! [`action_permissions`](crate::rules::insufficient_permissions::action_permissions) lists.

use std::collections::BTreeMap;
use std::sync::LazyLock;

use jactionlint_config::ignores::is_statically_false;
use jactionlint_core::gofmt::{go_quote, go_to_lower};
use jactionlint_core::{Fix, NoFix, NoFixCode, TextEdit};
use jactionlint_fix::source::SrcDoc;
use jactionlint_workflow::ast::{Exec, Job, Workflow};
use jactionlint_workflow::uses::{UsesKind, UsesRef};
use regex::Regex;

use crate::rules::insufficient_permissions::action_permissions::{ActionStep, action_permission};
use crate::rules::insufficient_permissions::job_command_needs;
use crate::rules::permissions::{LEVEL_READ, permission_level_name};
use crate::support::posture::{flatten_steps, step_action};
use crate::support::run_context::RunContext;

/// `readOnlyActions`: the actions which are known to work with the "contents: read" permission only. They use the
/// GITHUB_TOKEN to read the repository or do not use it at all (the artifact and cache services have their own
/// credentials). An action which is not listed here may need more.
const READ_ONLY_ACTIONS: &[&str] = &[
    "actions/checkout",
    "actions/cache",
    "actions/upload-artifact",
    "actions/download-artifact",
    "actions/setup-node",
    "actions/setup-python",
    "actions/setup-go",
    "actions/setup-java",
    "actions/setup-dotnet",
    "actions/setup-ruby",
    "ruby/setup-ruby",
    "jdx/mise-action",
    "dtolnay/rust-toolchain",
    "swatinem/rust-cache",
    "docker/setup-buildx-action",
    "docker/setup-qemu-action",
    "astral-sh/setup-uv",
    "pnpm/action-setup",
    "oven-sh/setup-bun",
    "denoland/setup-deno",
    "hashicorp/setup-terraform",
    "actions/upload-pages-artifact",
    "extractions/setup-just",
    "taiki-e/install-action",
    "actions-rust-lang/setup-rust-toolchain",
];

/// `tokenUseRe`: the text of a workflow which uses the GITHUB_TOKEN or the GitHub API or CLI from a script, which
/// usually needs more than "contents: read". Go's `\b` and `\s` are ASCII.
static TOKEN_USE_RE: LazyLock<Regex> = LazyLock::new(|| {
    Regex::new(
        r"(?i)github_token|github\.token|(?-u:\b)gh_token(?-u:\b)|(?-u:\b)gh[\t\n\f\r ]+[a-z]|(?-u:\b)git[\t\n\f\r ]+push(?-u:\b)|api\.github\.com|(?-u:\b)hub[\t\n\f\r ]+[a-z]|secrets:[\t\n\f\r ]*inherit",
    )
    .unwrap()
});

/// `fixMissingPermissions`: [`fix_missing_permissions_why`] without the reason.
pub fn fix_missing_permissions(w: &Workflow, src: &[u8]) -> Option<Fix> {
    fix_missing_permissions_why(w, src).0
}

/// `fixMissingPermissionsWhy`: the fix which adds "permissions: contents: read" to the workflow, or the reason for the
/// lack of a fix when there is one that the person should know: the file is in a shape the fix understands, but the
/// jobs need what it cannot write. It is `(None, None)` for a reusable-only workflow.
///
/// The fix is unsafe unless the jobs without "permissions:" are known to need nothing but reading the repository:
/// "contents: read" removes every other permission from the GITHUB_TOKEN, which breaks a job commenting on a pull
/// request, publishing a package and so on.
///
/// `src` is the content of the file as it was read (`Workflow.Source` of v2), with its byte order mark.
pub fn fix_missing_permissions_why(w: &Workflow, src: &[u8]) -> (Option<Fix>, Option<NoFix>) {
    let callable = w.find_workflow_call_event().is_some();
    if callable && w.on.as_ref().is_some_and(|on| on.len() == 1) {
        // A reusable-only workflow gets at most the permissions its caller grants. Setting "contents: read" in the
        // callee makes GitHub reject every caller which grants less, and the callers are in other files, so there is
        // no value that is right to write. The rule does not report it, and no fix exists.
        return (None, None);
    }
    let shape = || {
        Some(NoFix {
            code: NoFixCode::UnsupportedShape,
            reason: "the workflow is not written in a way the fix can edit exactly, add the top-level \"permissions:\" by hand".to_string(),
            option: String::new(),
        })
    };
    let Some(d) = SrcDoc::new(src) else { return (None, shape()) };
    if d.top_level_key("permissions").is_some() {
        return (None, shape()); // the parser did not see it, so the shape is not understood
    }
    let Some((line, indent, inline)) = d.top_level_key("on").or_else(|| d.top_level_key("\"on\"")) else {
        return (None, shape());
    };
    let Some(end) = d.entry_end(line, indent, &inline) else { return (None, shape()) };
    // The new key goes at the indentation of the other keys of the root mapping
    let pad = " ".repeat(indent);
    let unit = " ".repeat(d.indent_unit());
    let mut edits =
        vec![d.insert_after_line(
            end,
            &[String::new(), format!("{pad}permissions:"), format!("{pad}{unit}contents: read")],
        )];
    let mut desc = "Add permissions: contents: read".to_string();
    let mut unsafe_ = callable || !only_reads_repository(w, src);
    // A job whose actions need more than reading the repository gets a block of its own with the scopes which the
    // documentation of the action lists (the table of action_permissions.go). "contents: read" at the workflow level
    // would break it, so the block comes with the same fix. It widens the token of the job, so the fix is unsafe.
    let job_edits = match job_permission_edits(w, &d, &unit) {
        Ok(e) => e,
        Err(why) => return (None, Some(why)),
    };
    if !job_edits.is_empty() {
        edits.extend(job_edits);
        desc += ", and the permissions which the actions of some jobs need";
        unsafe_ = true;
    }
    // A workflow which is also called (workflow_call) gets the permissions its callers grant when they call it, which
    // the callee cannot know, so the fix is never safe there.
    (Some(Fix { description: desc, unsafe_, edits }), None)
}

/// `onlyReadsRepository`: whether the jobs which have no "permissions:" look like they work with the "contents: read"
/// permission. It is a heuristic and errs on the side of saying no.
///
/// What it looks at: the text of the file for the token and the GitHub API ([`TOKEN_USE_RE`]); a job that calls a
/// reusable workflow; a job with container: or services:, whatever the image and the credentials, because GitHub pulls
/// an image of ghcr.io with the GITHUB_TOKEN without the file naming it and "contents: read" removes "packages: read";
/// and every action, which has to be one of [`READ_ONLY_ACTIONS`].
pub fn only_reads_repository(w: &Workflow, src: &[u8]) -> bool {
    if TOKEN_USE_RE.is_match(&String::from_utf8_lossy(src)) {
        return false;
    }
    for j in w.jobs.iter().flat_map(|m| m.values()) {
        if j.permissions.is_some() {
            continue;
        }
        if j.workflow_call.is_some() {
            return false;
        }
        if j.container.is_some() || j.services.is_some() {
            // GitHub pulls the images with the GITHUB_TOKEN when they are in ghcr.io, without the file saying so and
            // "contents: read" removes "packages: read"
            return false;
        }
        // the steps of `parallel:` groups too, which v2 skips (`onlyReadsRepository` reads `j.Steps`)
        for s in flatten_steps(j.steps.as_deref().unwrap_or_default()) {
            let Some(Exec::Action(a)) = &s.exec else { continue };
            let Some(uses) = &a.uses else { continue };
            let u = UsesRef::parse(&uses.value);
            if u.kind != UsesKind::Action
                || !READ_ONLY_ACTIONS.contains(&go_to_lower(&format!("{}/{}", u.owner, u.repo)).as_str())
            {
                return false;
            }
        }
    }
    true
}

/// `tableScopes`: the scopes which the table of the actions lists, as everything the step needs, for the actions of
/// the job: scope to level. It is what the fix writes for a job that needs more than reading the repository. A step of
/// another kind and an action which is not in the table add nothing: the fix never writes a scope that no
/// documentation lists. An action which the table knows but does not determine (it has more needs in private
/// repositories, or one of several scopes would do) is returned in the second list, because "contents: read" would
/// break the job and the fix cannot say what to write instead.
pub fn table_scopes(w: &Workflow, j: &Job) -> (BTreeMap<&'static str, u8>, Vec<String>) {
    let mut ctx = RunContext::default();
    ctx.enter_workflow(w);
    ctx.enter_job(j);
    let mut scopes: BTreeMap<&'static str, u8> = BTreeMap::new();
    let mut inexact = Vec::new();
    for s in flatten_steps(j.steps.as_deref().unwrap_or_default()) {
        if is_statically_false(s.if_.as_ref()) {
            continue;
        }
        let Some((a, r)) = step_action(s) else { continue };
        if r.kind != UsesKind::Action {
            continue;
        }
        let name = r.canonical_name();
        let Some(entry) = action_permission(&name) else { continue };
        let needs = (entry.needs)(&ActionStep { step: s, act: a, ctx: Some(&ctx), job: Some(j) });
        if needs.pedantic || needs.all.len() + needs.any.len() == 0 {
            continue;
        }
        if a.inputs_unknown() || !needs.exact {
            // the inputs may give another token, so what the action needs is not told
            inexact.push(name);
            continue;
        }
        for n in &needs.all {
            let l = scopes.entry(n.scope).or_insert(0);
            *l = (*l).max(n.level);
        }
    }
    (scopes, inexact)
}

/// `jobPermissionEdits`: the edits which add the "permissions:" a job needs, for each job of the workflow that sets
/// none and whose actions need more than "contents: read" according to the table. The block repeats "contents: read"
/// because the permissions of a job replace the ones of the workflow. It is the reason instead when a job that needs a
/// block is not written in a shape the edit understands, or runs an action which the table does not determine: writing
/// only the workflow level would then break the job, so there is no fix.
fn job_permission_edits(w: &Workflow, d: &SrcDoc, unit: &str) -> Result<Vec<TextEdit>, NoFix> {
    let mut jobs: Vec<&Job> = w.jobs.iter().flat_map(|m| m.values()).collect();
    // In the order of the file, so that the reason names the first job
    jobs.sort_by_key(|j| j.id.pos.line);
    let mut edits = Vec::new();
    for j in jobs {
        if j.permissions.is_some() || j.workflow_call.is_some() {
            continue;
        }
        let (mut scopes, mut inexact) = table_scopes(w, j);
        // A command or an action which pushes needs a scope the table does not know exactly: a push needs "contents:
        // write", but a script may do more (gh calls, API calls), so the job is not determined
        if let Some(cmd) = job_command_needs(w, j).into_iter().next() {
            inexact.push(cmd);
        }
        if let Some(first) = inexact.first() {
            return Err(NoFix {
                code: NoFixCode::NeedsJudgment,
                reason: format!(
                    "the job {} runs {first}, which needs permissions that jactionlint cannot determine exactly (see the documentation of the action), so \"contents: read\" would break it. set the permissions of the job by hand",
                    go_quote(&j.id.value)
                ),
                option: String::new(),
            });
        }
        if scopes.is_empty() {
            continue;
        }
        scopes.entry("contents").or_insert(LEVEL_READ);
        let Some(site) = d.locate_job_without(j, "permissions") else {
            return Err(NoFix {
                code: NoFixCode::UnsupportedShape,
                reason: format!(
                    "the job {} needs permissions of its own and is not written in a way the fix can edit exactly, set them by hand",
                    go_quote(&j.id.value)
                ),
                option: String::new(),
            });
        };
        let pad = " ".repeat(site.body_indent);
        let mut lines = vec![format!("{pad}permissions:")];
        for (n, l) in &scopes {
            lines.push(format!("{pad}{unit}{n}: {}", permission_level_name(*l)));
        }
        edits.push(d.insert_after_line(site.after, &lines));
    }
    edits.sort_by_key(|e| e.start);
    Ok(edits)
}

#[cfg(test)]
mod tests {
    use jactionlint_core::Error;
    use jactionlint_fix::engine::{FixMode, apply_fixes};

    use super::*;
    use crate::rules::triggers_test::{config, lint};
    use crate::rules::{insufficient_permissions, require_permissions};

    fn parse(src: &str) -> Workflow {
        let (w, errs) = jactionlint_workflow::parse(src);
        assert!(errs.is_empty(), "{errs:?}");
        w.unwrap()
    }

    /// `TestFixMissingPermissionsFromTheTable`: the fix writes the scopes which the table of the actions lists, on the
    /// job.
    #[test]
    fn from_the_table() {
        let tests: &[(&str, &str, &str, bool)] = &[
            (
                "an exact entry gets a block on its job",
                "on: push\njobs:\n  build:\n    runs-on: ubuntu-latest\n    steps:\n      - uses: actions/checkout@v4\n  release:\n    runs-on: ubuntu-latest\n    steps:\n      - uses: actions/checkout@v4\n      - uses: softprops/action-gh-release@v2\n",
                "on: push\n\npermissions:\n  contents: read\njobs:\n  build:\n    runs-on: ubuntu-latest\n    steps:\n      - uses: actions/checkout@v4\n  release:\n    runs-on: ubuntu-latest\n    permissions:\n      contents: write\n    steps:\n      - uses: actions/checkout@v4\n      - uses: softprops/action-gh-release@v2\n",
                true,
            ),
            (
                "the scopes of several actions of a job are joined and sorted, and contents: read stays",
                "on: push\njobs:\n  deploy:\n    name: Deploy\n    runs-on: ubuntu-latest\n    timeout-minutes: 10\n    steps:\n      - uses: actions/deploy-pages@v4\n      - uses: aws-actions/configure-aws-credentials@v4\n        with:\n          role-to-assume: arn:aws:iam::1:role/x\n          aws-region: us-east-1\n",
                "on: push\n\npermissions:\n  contents: read\njobs:\n  deploy:\n    name: Deploy\n    runs-on: ubuntu-latest\n    permissions:\n      contents: read\n      id-token: write\n      pages: write\n    timeout-minutes: 10\n    steps:\n      - uses: actions/deploy-pages@v4\n      - uses: aws-actions/configure-aws-credentials@v4\n        with:\n          role-to-assume: arn:aws:iam::1:role/x\n          aws-region: us-east-1\n",
                true,
            ),
            (
                "a job with a token of its own needs nothing from the table",
                "on: push\njobs:\n  release:\n    runs-on: ubuntu-latest\n    steps:\n      - uses: softprops/action-gh-release@v2\n        with:\n          token: ${{ secrets.PAT }}\n",
                "on: push\n\npermissions:\n  contents: read\njobs:\n  release:\n    runs-on: ubuntu-latest\n    steps:\n      - uses: softprops/action-gh-release@v2\n        with:\n          token: ${{ secrets.PAT }}\n",
                true,
            ),
            (
                "a job with permissions of its own is left alone",
                "on: push\njobs:\n  release:\n    runs-on: ubuntu-latest\n    permissions: {}\n    steps:\n      - run: echo\n  other:\n    runs-on: ubuntu-latest\n    steps:\n      - uses: actions/checkout@v4\n",
                "on: push\n\npermissions:\n  contents: read\njobs:\n  release:\n    runs-on: ubuntu-latest\n    permissions: {}\n    steps:\n      - run: echo\n  other:\n    runs-on: ubuntu-latest\n    steps:\n      - uses: actions/checkout@v4\n",
                false,
            ),
        ];
        for (what, src, want, unsafe_) in tests {
            let f = fix_missing_permissions(&parse(src), src.as_bytes()).unwrap_or_else(|| panic!("{what}: no fix"));
            assert_eq!(f.unsafe_, *unsafe_, "{what}");
            let e = Error { id: "missing-permissions".into(), fix: Some(f), ..Default::default() };
            let (out, n) = apply_fixes(src.as_bytes(), &[e], FixMode::Unsafe);
            assert_eq!(n, 1, "{what}");
            let out = String::from_utf8(out).unwrap();
            assert_eq!(out, *want, "{what}");
            // What the fix wrote is what the rules ask for: no finding of the permissions rules is left
            let cfg =
                config("profile: default\nrules:\n  missing-permissions: error\n  insufficient-permissions: error\n");
            let errs = lint(&[&require_permissions::FACTORY, &insufficient_permissions::FACTORY], Some(cfg), &out);
            assert!(errs.is_empty(), "{what}: after the fix: {errs:?}");
        }
    }

    /// `TestFixMissingPermissionsWithAJobOfAnotherShape`: a job which needs a block but is not written in the block
    /// style cannot get one, and writing only the workflow level would break it, so there is no fix.
    #[test]
    fn with_a_job_of_another_shape() {
        let src =
            "on: push\njobs:\n  release: {runs-on: ubuntu-latest, steps: [{uses: softprops/action-gh-release@v2}]}\n";
        let (f, why) = fix_missing_permissions_why(&parse(src), src.as_bytes());
        assert!(f.is_none(), "want no fix: {f:?}");
        assert_eq!(why.map(|w| w.code), Some(NoFixCode::UnsupportedShape));
    }

    /// `TestFixMissingPermissionsWithAnActionTheTableDoesNotDetermine`: an action which the table does not determine
    /// leaves no fix, with the reason: "contents: read" would break the job.
    #[test]
    fn with_an_action_the_table_does_not_determine() {
        for uses in ["github/codeql-action/upload-sarif@v3", "actions/stale@v9"] {
            let src = format!(
                "on: push\njobs:\n  a:\n    runs-on: ubuntu-latest\n    steps:\n      - uses: actions/checkout@v4\n  b:\n    runs-on: ubuntu-latest\n    steps:\n      - uses: {uses}\n"
            );
            let (f, why) = fix_missing_permissions_why(&parse(&src), src.as_bytes());
            assert!(f.is_none() && why.as_ref().is_some_and(|w| w.code == NoFixCode::NeedsJudgment), "{uses}: {why:?}");
            let cfg = config("profile: default\nrules:\n  missing-permissions: error\n");
            let errs = lint(&[&require_permissions::FACTORY], Some(cfg), &src);
            assert_eq!(errs.len(), 2, "{uses}");
            assert!(
                errs[0].fix.is_none() && errs[0].no_fix.as_ref().is_some_and(|w| w.code == NoFixCode::NeedsJudgment),
                "{uses}: the findings carry the reason: {errs:?}"
            );
        }
    }

    /// `TestFixMissingPermissionsWithUnknownInputs`: a step whose inputs are an expression may give another token, so
    /// what its action needs is not told and there is no fix.
    #[test]
    fn with_unknown_inputs() {
        for with in [
            "        with: ${{ fromJSON(inputs.with) }}\n",
            "        with:\n          files: a\n          ${{ insert }}: ${{ matrix.inputs }}\n",
        ] {
            let src = format!(
                "on: push\njobs:\n  a:\n    runs-on: ubuntu-latest\n    steps:\n      - uses: softprops/action-gh-release@v2\n{with}"
            );
            let (f, why) = fix_missing_permissions_why(&parse(&src), src.as_bytes());
            assert!(
                f.is_none() && why.as_ref().is_some_and(|w| w.code == NoFixCode::NeedsJudgment),
                "{with:?}: {why:?}"
            );
        }
    }

    /// `TestFixMissingPermissionsWithCommands`: a job with a command or an action which pushes needs "contents:
    /// write", which the table of the actions does not know for the job, so "contents: read" would break it.
    #[test]
    fn with_commands() {
        let steps = [
            (
                "a push",
                "      - uses: actions/checkout@v4\n      - uses: softprops/action-gh-release@v2\n      - run: git push\n",
            ),
            (
                "auto commit",
                "      - uses: actions/checkout@v4\n      - uses: peter-evans/create-pull-request@v7\n      - uses: stefanzweifel/git-auto-commit-action@v5\n",
            ),
            (
                "a gh command",
                "      - uses: softprops/action-gh-release@v2\n      - run: gh release create v1\n        env:\n          GH_TOKEN: ${{ github.token }}\n",
            ),
            (
                "gh pr create",
                "      - uses: actions/checkout@v4\n      - run: gh pr create --fill\n        env:\n          GH_TOKEN: ${{ secrets.GITHUB_TOKEN }}\n",
            ),
            ("a push alone", "      - uses: actions/checkout@v4\n      - run: git push\n"),
            (
                "gh in a group",
                "      - run: gh release upload v1 a\n        env:\n          GH_TOKEN: ${{ github.token }}\n",
            ),
        ];
        for (what, body) in steps {
            let src = format!("on: push\njobs:\n  a:\n    runs-on: ubuntu-latest\n    steps:\n{body}");
            let (f, why) = fix_missing_permissions_why(&parse(&src), src.as_bytes());
            assert!(f.is_none() && why.as_ref().is_some_and(|w| w.code == NoFixCode::NeedsJudgment), "{what}: {why:?}");
        }
        // A command which the rule does not judge (another token) does not take the fix away
        let other = "on: push\njobs:\n  a:\n    runs-on: ubuntu-latest\n    steps:\n      - uses: actions/checkout@v4\n        with:\n          token: ${{ secrets.PAT }}\n      - run: git push\n";
        assert!(
            fix_missing_permissions_why(&parse(other), other.as_bytes()).0.is_some(),
            "a push with a token of its own needs nothing from the GITHUB_TOKEN"
        );
    }

    /// The reason names the job and the action, as v2 words it.
    #[test]
    fn reason_names_the_first_job() {
        let src = "on: push\njobs:\n  b:\n    runs-on: ubuntu-latest\n    steps:\n      - uses: actions/stale@v9\n  a:\n    runs-on: ubuntu-latest\n    steps:\n      - run: git push\n";
        let (_, why) = fix_missing_permissions_why(&parse(src), src.as_bytes());
        assert_eq!(
            why.unwrap().reason,
            "the job \"b\" runs actions/stale, which needs permissions that jactionlint cannot determine exactly (see the documentation of the action), so \"contents: read\" would break it. set the permissions of the job by hand"
        );
    }

    #[test]
    fn token_use() {
        for (text, want) in [
            ("run: gh pr list", true),
            ("GH_TOKEN: x", true),
            ("run: git   push", true),
            ("run: git pushed", false),
            ("run: ghx foo", false),
            ("secrets: inherit", true),
            ("url: https://api.github.com/x", true),
            ("run: echo", false),
        ] {
            assert_eq!(TOKEN_USE_RE.is_match(text), want, "{text}");
        }
    }
}
