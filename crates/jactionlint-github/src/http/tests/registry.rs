//! registry_http_test.go, registry_denied_test.go, registry_empty_token_test.go and registry_token_test.go.

use std::sync::Arc;
use std::time::{Duration, SystemTime};

use super::super::util::base64_encode;
use super::fake::{FakeRegistry, Gate, REGISTRY_TEST_DIGEST, Resp, registry_client, registry_client_timeout};
use crate::client::Ctx;
use crate::error::Sentinel;
use crate::session::{
    FailureKind, ImageDigestClient, REGISTRY_DOCKER_HUB, REGISTRY_GHCR, classify_failure, classify_registry_failure,
};

#[test]
fn docker_hub() {
    let hub = FakeRegistry::new();
    let c = registry_client(Some(&hub), None, "ghp_secret");
    let ctx = Ctx::new();
    assert_eq!(c.image_digest(&ctx, REGISTRY_DOCKER_HUB, "library/alpine", "3.19").unwrap(), REGISTRY_TEST_DIGEST);
    let (tokens, manifests) = hub.requests();
    assert_eq!(tokens, vec!["repository:library/alpine:pull|"], "an anonymous token for the repository");
    assert!(
        manifests.len() == 1
            && manifests[0]
                .starts_with("HEAD /v2/library/alpine/manifests/3.19|Bearer t-repository:library/alpine:pull|"),
        "manifest request: {manifests:?}"
    );
    for mt in ["application/vnd.oci.image.index.v1+json", "application/vnd.docker.distribution.manifest.list.v2+json"] {
        assert!(manifests[0].contains(mt), "the request must accept {mt}");
    }
    // The token of the repository is used again
    c.image_digest(&ctx, REGISTRY_DOCKER_HUB, "library/alpine", "3.20").unwrap();
    assert_eq!(hub.requests().0.len(), 1, "one token for the repository");
}

#[test]
fn never_sends_credentials_to_docker_hub() {
    let hub = FakeRegistry::new();
    hub.manifest(|_| Resp::status(401));
    let c = registry_client(Some(&hub), None, "ghp_secret");
    let e = c.image_digest(&Ctx::new(), REGISTRY_DOCKER_HUB, "acme/private", "1").unwrap_err();
    assert!(e.is(Sentinel::ImageNotFound), "a private image looks like a missing one: {e}");
    let (tokens, manifests) = hub.requests();
    assert!(tokens.len() == 1 && manifests.len() == 1, "no second try with credentials: {tokens:?} {manifests:?}");
    for r in tokens.iter().chain(&manifests) {
        assert!(!r.contains("Basic") && !r.contains("ghp_secret"), "credentials sent to Docker Hub: {r}");
    }
}

#[test]
fn ghcr() {
    let ctx = Ctx::new();
    // public
    let ghcr = FakeRegistry::new();
    let c = registry_client(None, Some(&ghcr), "ghp_secret");
    assert_eq!(c.image_digest(&ctx, REGISTRY_GHCR, "astral-sh/uv", "0.5.0").unwrap(), REGISTRY_TEST_DIGEST);
    let tokens = ghcr.requests().0;
    assert!(tokens.len() == 1 && !tokens[0].contains("Basic"), "a public image is asked for anonymously: {tokens:?}");

    // private falls back to the token
    let ghcr = FakeRegistry::new();
    ghcr.manifest(|r| {
        if r.header("Authorization") == "Bearer t-repository:acme/private:pull" && r.header("X-Token-Requests") == "1" {
            return Resp::status(401); // The anonymous token cannot read it
        }
        Resp::status(200).header("Docker-Content-Digest", REGISTRY_TEST_DIGEST)
    });
    let c = registry_client(None, Some(&ghcr), "ghp_secret");
    assert_eq!(c.image_digest(&ctx, REGISTRY_GHCR, "acme/private", "1").unwrap(), REGISTRY_TEST_DIGEST);
    let tokens = ghcr.requests().0;
    assert!(tokens.len() == 2 && tokens[0].ends_with('|'), "an anonymous request first: {tokens:?}");
    let want = format!("Basic {}", base64_encode(b"jactionlint:ghp_secret"));
    assert!(tokens[1].ends_with(&format!("|{want}")), "the second request carries the token: {}", tokens[1]);

    // not visible with the token either
    let ghcr = FakeRegistry::new();
    ghcr.manifest(|_| Resp::status(404));
    let e = registry_client(None, Some(&ghcr), "ghp_secret")
        .image_digest(&ctx, REGISTRY_GHCR, "acme/nothing", "1")
        .unwrap_err();
    assert!(e.is(Sentinel::ImageNotFound) && !e.text().contains("ghp_secret"), "{e}");

    // without a token there is no second try
    let ghcr = FakeRegistry::new();
    ghcr.manifest(|_| Resp::status(401));
    let e = registry_client(None, Some(&ghcr), "").image_digest(&ctx, REGISTRY_GHCR, "acme/private", "1").unwrap_err();
    assert!(e.is(Sentinel::ImageNotFound), "{e}");
    assert_eq!(ghcr.requests().0.len(), 1);
}

#[test]
fn ghcr_retries_a_forbidden_manifest_with_the_token() {
    let ghcr = FakeRegistry::new();
    ghcr.manifest(|r| {
        if r.header("X-Token-Requests").parse::<usize>().unwrap_or(0) < 2 {
            return Resp::status(403); // The anonymous token cannot read the package
        }
        Resp::status(200).header("Docker-Content-Digest", REGISTRY_TEST_DIGEST)
    });
    let d =
        registry_client(None, Some(&ghcr), "ghp_secret").image_digest(&Ctx::new(), REGISTRY_GHCR, "acme/private", "1");
    assert_eq!(d.unwrap(), REGISTRY_TEST_DIGEST);
}

fn hub_digest(hub: &FakeRegistry) -> crate::error::GhResult<String> {
    registry_client(Some(hub), None, "").image_digest(&Ctx::new(), REGISTRY_DOCKER_HUB, "library/alpine", "1")
}

#[test]
fn errors() {
    // not found
    let hub = FakeRegistry::new();
    hub.manifest(|_| Resp::status(404));
    let e =
        registry_client(Some(&hub), None, "").image_digest(&Ctx::new(), REGISTRY_DOCKER_HUB, "library/nothing", "1");
    assert!(e.unwrap_err().is(Sentinel::ImageNotFound));
    // rate limit
    let hub = FakeRegistry::new();
    hub.manifest(|_| Resp::status(429));
    assert!(hub_digest(&hub).unwrap_err().is(Sentinel::RegistryRateLimited));
    // rate limit of the token service
    let hub = FakeRegistry::new();
    hub.token(|_| Resp::status(429));
    assert!(hub_digest(&hub).unwrap_err().is(Sentinel::RegistryRateLimited));
    // a server error
    let hub = FakeRegistry::new();
    hub.manifest(|_| Resp::status(502));
    let e = hub_digest(&hub).unwrap_err();
    assert!(e.registry_status() == Some(502) && !e.is(Sentinel::ImageNotFound), "{e}");
    // a digest which is not sha256
    let bad = [
        String::new(),
        "sha256:abc".to_string(),
        format!("md5:{}", "a".repeat(32)),
        format!("sha256:{}", "g".repeat(64)),
        format!("{REGISTRY_TEST_DIGEST}\nX-Evil: 1"),
    ];
    for d in bad {
        let hub = FakeRegistry::new();
        let d2 = d.clone();
        hub.manifest(move |_| {
            if !d2.is_empty() && !d2.contains('\n') {
                return Resp::status(200).header("Docker-Content-Digest", d2.clone());
            }
            Resp::status(200)
        });
        assert!(hub_digest(&hub).is_err(), "{d:?} must not be accepted");
    }
    // the digest is lower case
    let hub = FakeRegistry::new();
    hub.manifest(|_| {
        let d = format!("{}{}", REGISTRY_TEST_DIGEST[..7].to_uppercase(), &REGISTRY_TEST_DIGEST[7..]);
        Resp::status(200).header("Docker-Content-Digest", d)
    });
    assert_eq!(hub_digest(&hub).unwrap(), REGISTRY_TEST_DIGEST);
    // a token answer which is not a token
    let hub = FakeRegistry::new();
    hub.token(|_| Resp::ok("<html>"));
    assert!(hub_digest(&hub).is_err());
    // a huge token answer is cut
    let hub = FakeRegistry::new();
    hub.token(|_| Resp::ok(format!(r#"{{"token":"{}"}}"#, "a".repeat(1 << 20))));
    assert!(hub_digest(&hub).is_err(), "the answer is over the limit and cannot be a valid document");
    // a registry which does not answer
    let hub = FakeRegistry::new();
    let gate = Gate::default();
    let g = gate.clone();
    hub.manifest(move |_| {
        g.wait();
        Resp::status(200)
    });
    let c = registry_client_timeout(Some(&hub), None, "", Some(Duration::from_millis(50)));
    let r = c.image_digest(&Ctx::new(), REGISTRY_DOCKER_HUB, "library/alpine", "1");
    gate.open();
    let e = r.unwrap_err();
    assert_eq!(classify_failure(&e), FailureKind::Timeout, "a timeout is expected: {e}");
    // a canceled run
    let hub = FakeRegistry::new();
    let ctx = Ctx::new();
    ctx.cancel();
    let e = registry_client(Some(&hub), None, "").image_digest(&ctx, REGISTRY_DOCKER_HUB, "library/alpine", "1");
    assert!(e.unwrap_err().is(Sentinel::Canceled));
    // a redirect of an authenticated request to another host is refused
    let other = FakeRegistry::new();
    let hub = FakeRegistry::new();
    let to = format!("{}/v2/library/alpine/manifests/1", other.url);
    hub.manifest(move |_| Resp::redirect(&to, 307));
    let c = registry_client_timeout(Some(&hub), None, "", Some(Duration::from_secs(20)));
    assert!(
        c.image_digest(&Ctx::new(), REGISTRY_DOCKER_HUB, "library/alpine", "1").is_err(),
        "a redirect with a token"
    );
    assert!(other.requests().1.is_empty(), "the other host was asked");
}

#[test]
fn offline_and_names() {
    let hub = FakeRegistry::new();
    let mut c = registry_client(Some(&hub), None, "");
    c.offline = true;
    let ctx = Ctx::new();
    let e = c.image_digest(&ctx, REGISTRY_DOCKER_HUB, "library/alpine", "1").unwrap_err();
    assert!(e.is(Sentinel::ImagesOffline), "the mode which never uses the network: {e}");
    c.offline = false;
    for (repo, tag) in [
        ("Library/Alpine", "1"),
        ("library/alpine", ""),
        ("library/alpine", "a b"),
        ("library/../x", "1"),
        ("library/alpine", "../1"),
        ("library//alpine", "1"),
    ] {
        assert!(c.image_digest(&ctx, REGISTRY_DOCKER_HUB, repo, tag).is_err(), "{repo}:{tag} must be refused");
    }
    assert!(c.image_digest(&ctx, "quay.io", "a/b", "1").is_err(), "another registry must be refused");
    let (t, m) = hub.requests();
    assert!(t.is_empty() && m.is_empty(), "requests for refused names: {t:?} {m:?}");
}

/// What a status means depends on the registry and on the request: a token service which refuses is a failure of
/// the registry, a manifest which the registry refuses after it gave a token is an image which is private or absent.
#[test]
fn statuses_of_both_registries_at_both_stages() {
    let token = [
        (401, false, FailureKind::Unauthorized),
        (403, false, FailureKind::Forbidden),
        (404, false, FailureKind::NotFound),
        (429, false, FailureKind::RateLimit),
        (500, false, FailureKind::Server),
    ];
    let manifest = [
        (401, true, FailureKind::NotFound),
        (403, true, FailureKind::NotFound),
        (404, true, FailureKind::NotFound),
        (429, false, FailureKind::RateLimit),
        (500, false, FailureKind::Server),
    ];
    for reg in [REGISTRY_DOCKER_HUB, REGISTRY_GHCR] {
        for (stage, table) in [("token service", token), ("manifest", manifest)] {
            for (code, not_found, kind) in table {
                let name = format!("{reg} {stage} {code}");
                let f = FakeRegistry::new();
                if stage == "manifest" {
                    f.manifest(move |_| Resp::status(code));
                } else {
                    f.token(move |_| Resp::status(code));
                }
                let c = if reg == REGISTRY_DOCKER_HUB {
                    registry_client(Some(&f), None, "")
                } else {
                    registry_client(None, Some(&f), "")
                };
                let e = c.image_digest(&Ctx::new(), reg, "acme/img", "1").unwrap_err();
                assert_eq!(e.is(Sentinel::ImageNotFound), not_found, "{name}: {e}");
                if !not_found {
                    assert_eq!(e.registry_status(), Some(code), "{name}: the status is kept: {e}");
                }
                assert_eq!(classify_registry_failure(&e), kind, "{name}: {e}");
            }
        }
    }
}

/// A token answer without a token is an error of the token service: no manifest request goes out, nothing is
/// cached.
#[test]
fn token_answer_without_a_token() {
    for body in [r#"{}"#, r#"{"token":""}"#, r#"{"access_token":""}"#, r#"{"expires_in":300}"#] {
        let hub = FakeRegistry::new();
        hub.token(move |_| Resp::ok(body));
        let c = registry_client(Some(&hub), None, "");
        let e = c.image_digest(&Ctx::new(), REGISTRY_DOCKER_HUB, "library/alpine", "1").unwrap_err();
        assert!(!e.is(Sentinel::ImageNotFound), "{body}: want an error about the token: {e}");
        assert!(hub.requests().1.is_empty(), "{body}: a manifest request without a token");
        assert!(c.tokens.lock().unwrap().is_empty(), "{body}: an empty token was cached");
    }
}

#[test]
fn tokens_expire() {
    let ctx = Ctx::new();
    for (name, expires_in, after, token_reqs) in [
        ("within the time it says", r#","expires_in":300"#, 200, 1),
        ("after the time it says", r#","expires_in":300"#, 295, 2),
        ("nothing said: 60 seconds", "", 30, 1),
        ("nothing said, later", "", 55, 2),
        ("too short to keep", r#","expires_in":5"#, 0, 2),
    ] {
        let hub = FakeRegistry::new();
        hub.token(move |_| Resp::ok(format!(r#"{{"token":"t"{expires_in}}}"#)));
        let mut c = registry_client(Some(&hub), None, "");
        let now = Arc::new(std::sync::Mutex::new(crate::time::parse_rfc3339("2026-10-13T12:00:00Z").unwrap()));
        let n2 = now.clone();
        c.now = Arc::new(move || *n2.lock().unwrap());
        c.image_digest(&ctx, REGISTRY_DOCKER_HUB, "library/alpine", "3.19").unwrap();
        let t: SystemTime = *now.lock().unwrap() + Duration::from_secs(after);
        *now.lock().unwrap() = t;
        c.image_digest(&ctx, REGISTRY_DOCKER_HUB, "library/alpine", "3.20").unwrap();
        assert_eq!(hub.requests().0.len(), token_reqs, "{name}");
    }
}
