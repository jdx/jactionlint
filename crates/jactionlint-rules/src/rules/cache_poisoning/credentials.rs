//! rule_cache_poisoning_credentials.go: the caches whose "path" holds a file with credentials, a pedantic check of
//! cache-poisoning (zizmor#723).

use jactionlint_core::gofmt::{go_quote, go_to_lower};
use jactionlint_workflow::ast::{Job, Workflow, go_space};
use jactionlint_workflow::uses::UsesKind;

use super::{ID, RuleCachePoisoning};
use crate::support::posture::{action_input, flatten_steps, is_false_literal, step_action};

/// `credentialDirs`: directories which hold credentials by their purpose: a cache of one of them saves the files.
const CREDENTIAL_DIRS: &[&str] = &[
    ".ssh",
    ".aws",
    ".docker",
    ".kube",
    ".gnupg",
    ".azure",
    ".config/gh",
    ".config/gcloud",
    ".config/doctl",
    ".config/hub",
];

/// `credentialFiles`: files that hold credentials, or the token of a registry, when they exist.
const CREDENTIAL_FILES: &[&str] = &[
    ".npmrc",
    ".yarnrc.yml",
    ".pypirc",
    ".netrc",
    ".git-credentials",
    ".docker/config.json",
    ".kube/config",
    ".m2/settings.xml",
    ".cargo/credentials",
    ".cargo/credentials.toml",
    ".gem/credentials",
    ".terraform.d/credentials.tfrc.json",
    ".env",
    ".pgpass",
    // files below the credential directories above: caching "~/.aws" is reported as a directory, and so are these
    // files (".aws/config" is not a secret and ".config/gh/config.yml" holds settings only)
    ".aws/credentials",
    ".aws/sso/cache",
    ".config/gh/hosts.yml",
    ".config/gcloud/credentials.db",
    ".config/gcloud/access_tokens.db",
    ".config/gcloud/application_default_credentials.json",
    ".azure/accessTokens.json",
    ".azure/msal_token_cache.json",
    ".config/doctl/config.yaml",
];

/// `envTemplateSuffixes`: the suffixes of the environment files that are templates or defaults.
const ENV_TEMPLATE_SUFFIXES: &[&str] =
    &["example", "sample", "template", "tpl", "dist", "defaults", "default", "schema", "tmpl", "skel"];

/// `privateKeyNames`: the default names of the private keys of ssh.
const PRIVATE_KEY_NAMES: &[&str] = &["id_rsa", "id_dsa", "id_ecdsa", "id_ed25519"];

/// `credentialPath`: which file of a "path" entry of a cache holds credentials: the name of the file or directory,
/// and `None` for any other path. The home directory can be written as "~", "$HOME" or "${HOME}", and the entry can
/// be a path of the workspace (".env", "./.npmrc", "**/.env").
pub(super) fn credential_path(entry: &str) -> Option<String> {
    let mut p = entry.trim_matches(go_space).trim_matches(['"', '\'']);
    if p.is_empty() || p.starts_with('!') {
        return None; // an exclusion
    }
    let mut home = false;
    for h in ["${HOME}", "$HOME", "~"] {
        if let Some(rest) = p.strip_prefix(h)
            && (rest.is_empty() || rest.starts_with('/'))
        {
            p = rest.strip_prefix('/').unwrap_or(rest);
            home = true;
            break;
        }
    }
    p = p.strip_prefix("./").unwrap_or(p);
    while let Some(r) = p.strip_prefix("**/") {
        p = r;
    }
    p = p.trim_end_matches('/');
    p = p.strip_suffix("/**").unwrap_or(p);
    p = p.strip_suffix("/*").unwrap_or(p);
    if p.contains(['*', '?', '[']) || p.contains("${{") {
        return None;
    }
    // Files of the workspace which hold a token: the repository's own .git and .npmrc and the environment file. The
    // other names are the ones of the home directory.
    if matches!(p, ".git" | ".npmrc" | ".yarnrc.yml" | ".env") {
        return Some(p.to_string());
    }
    if let Some(suffix) = p.strip_prefix(".env.")
        && !p.contains('/')
    {
        // .env.local, .env.production hold values; .env.example and the like are templates without secrets
        if ENV_TEMPLATE_SUFFIXES.contains(&go_to_lower(suffix).as_str()) {
            return None;
        }
        return Some(".env".to_string());
    }
    if !home {
        return None;
    }
    if CREDENTIAL_DIRS.contains(&p) || CREDENTIAL_FILES.contains(&p) {
        return Some(p.to_string());
    }
    if let Some((".ssh", name)) = p.split_once('/')
        && let Some(k) = PRIVATE_KEY_NAMES.iter().find(|k| **k == name)
    {
        return Some(format!(".ssh/{k}"));
    }
    None
}

fn credential_kind(what: &str) -> &'static str {
    match what {
        ".git" => {
            "the git config of the checkout keeps the token of actions/checkout unless persist-credentials is false"
        }
        _ if what.starts_with(".ssh") => "private keys of ssh",
        ".env" => "the secrets of an application",
        ".docker" | ".docker/config.json" => "the login of docker registries",
        ".npmrc" | ".yarnrc.yml" => "the token of an npm registry",
        _ => "the login of a service",
    }
}

/// `checkoutPersists`: a checkout of the job leaves the token in the git config: actions/checkout without
/// "persist-credentials: false".
fn checkout_persists(j: &Job) -> bool {
    flatten_steps(j.steps.as_deref().unwrap_or_default()).iter().any(|s| {
        step_action(s).is_some_and(|(a, r)| {
            r.is_repo_action("actions/checkout")
                && action_input(a, "persist-credentials").is_none_or(|v| !is_false_literal(v))
        })
    })
}

impl RuleCachePoisoning {
    /// `checkCredentialCaches`: reports the caches whose "path" holds a file with credentials, with the option
    /// pedantic of the rule. A cache is not private: a workflow of the repository that can read the key restores it.
    pub(super) fn check_credential_caches(&mut self, wf: &Workflow, j: &Job) {
        // "cache-mode: none" gives no access to the cache and "read" forbids saving to it: nothing is written then
        if j.cache_mode.as_ref().or(wf.cache_mode.as_ref()).is_some_and(|m| m.value == "none" || m.value == "read") {
            return;
        }
        for s in flatten_steps(j.steps.as_deref().unwrap_or_default()) {
            let Some((a, r)) = step_action(s) else { continue };
            if r.kind != UsesKind::Action {
                continue;
            }
            let name = r.canonical_name();
            if name != "actions/cache" && name != "actions/cache/save" {
                continue;
            }
            let Some(path) = action_input(a, "path") else { continue };
            // "lookup-only: true" skips the download only: on a miss of the key, the post step of actions/cache
            // saves the path as without it, and actions/cache/save does not read the input at all
            let mut pos = a.uses.as_ref().map(|u| u.pos).unwrap_or_default();
            if let Some(i) = a.inputs.as_ref().and_then(|m| m.get("path"))
                && i.value.pos.line > 0
            {
                pos = i.value.pos;
            }
            for entry in path.split(['\n', ',']).filter(|e| !e.is_empty()) {
                let Some(what) = credential_path(entry) else { continue };
                if what == ".git" && !checkout_persists(j) {
                    continue; // without a checkout that leaves its token in .git/config, the directory has none
                }
                let msg = format!(
                    "the cache saves {}, which can hold credentials ({}). a cache can be restored by other workflows of the repository, so what is in it is not secret. remove the path from the cache, or cache what the step downloads and not the configuration with the token",
                    go_quote(entry.trim_matches(go_space)),
                    credential_kind(&what)
                );
                self.base.report_id(ID, pos, msg);
            }
        }
    }
}
