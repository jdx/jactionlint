//! The tests of rule_unpinned_images_scripts_test.go.

use std::sync::Arc;

use jactionlint_core::Error;

use super::*;
use crate::pass::Visitor;
use crate::rule::RuleEnv;

const DIGEST: &str = "@sha256:0000000000000000000000000000000000000000000000000000000000000000";

/// The findings of the rule for the source, sorted as the linter sorts them (`lintFileWithConfig`).
fn lint(cfg: &str, src: &str) -> Vec<Error> {
    let cfg = Arc::new(jactionlint_config::parse_config(cfg.as_bytes()).unwrap());
    let (w, errs) = jactionlint_workflow::parse(src);
    assert!(errs.is_empty(), "{errs:?}");
    let mut env = RuleEnv::new("ci.yaml", src.as_bytes(), "");
    env.config = Some(cfg.clone());
    let mut rules = (FACTORY.new)(&mut env);
    for r in rules.iter_mut() {
        r.base_mut().set_config(cfg.clone());
    }
    let mut v = Visitor::new();
    for r in rules.iter_mut() {
        v.add_pass(r.as_mut());
    }
    v.visit(&w.unwrap()).unwrap();
    drop(v);
    let mut out: Vec<Error> = rules.iter_mut().flat_map(|r| r.base_mut().take_errs()).collect();
    out.sort_by(jactionlint_core::error::compare);
    out
}

fn images_cfg(opts: &str) -> String {
    format!("rules:\n  unpinned-images:\n    level: error\n{opts}")
}

fn findings(cfg: &str, src: &str) -> Vec<String> {
    lint(cfg, src).into_iter().filter(|e| e.id == "unpinned-images").map(|e| e.message).collect()
}

fn indent_script(s: &str) -> String {
    s.trim_end_matches('\n').split('\n').map(|l| format!("          {l}")).collect::<Vec<_>>().join("\n")
}

fn run_workflow(script: &str) -> String {
    format!(
        "on: push\njobs:\n  a:\n    runs-on: ubuntu-latest\n    steps:\n      - run: |\n{}\n",
        indent_script(script)
    )
}

#[test]
fn images_in_scripts() {
    let digest_run = format!("docker run --rm node:20{DIGEST} npm test");
    let tests: &[(&str, &str, &[&str])] = &[
        ("run without a tag", "docker run --rm alpine echo hi", &["alpine"]),
        ("run latest", "docker run alpine:latest", &["alpine:latest"]),
        ("run with a tag", "docker run --rm -v \"$PWD:/w\" -w /w node:20 npm test", &["node:20"]),
        ("run with a digest", &digest_run, &[]),
        (
            "run with the options of a cluster",
            "docker run -it --rm -e A=b -p 80:80 -v /a:/b --name x ghcr.io/o/tool:1",
            &["ghcr.io/o/tool:1"],
        ),
        ("value attached to a short option", "docker run -eA=b -p8080:80 alpine:3", &["alpine:3"]),
        ("cluster ending in a value option", "docker run -itv /a:/b alpine:3", &["alpine:3"]),
        ("an option with =", "docker run --network=host --entrypoint=sh alpine:3 -c true", &["alpine:3"]),
        ("end of options", "docker run --rm -- alpine:3 true", &["alpine:3"]),
        ("container run", "docker container run alpine:3", &["alpine:3"]),
        ("create", "docker create --name c alpine:3", &["alpine:3"]),
        ("pull", "docker pull alpine", &["alpine"]),
        ("pull with a platform", "docker image pull --platform linux/arm64 -q alpine:3", &["alpine:3"]),
        ("podman", "podman run --rm quay.io/o/img:1", &["quay.io/o/img:1"]),
        ("sudo", "sudo docker run alpine:3", &["alpine:3"]),
        ("global options", "docker -H unix:///x run alpine:3", &["alpine:3"]),
        ("two commands", "docker pull alpine:3\ndocker run alpine:3 true", &["alpine:3", "alpine:3"]),
        ("in a pipeline", "echo x | docker run -i alpine:3 cat", &["alpine:3"]),
        ("registry with a port", "docker run localhost:5000/img:1", &["localhost:5000/img:1"]),
        // not reported
        ("an option which is not known", "docker run --frobnicate alpine:3", &[]),
        ("a variable", "docker run \"$IMAGE\"", &[]),
        ("an expression", "docker run ${{ matrix.image }}", &[]),
        ("a command substitution", "docker run $(docker build -q .)", &[]),
        ("an image id", "docker run 3f2a1b9c8d7e", &[]),
        ("scratch", "docker run scratch", &[]),
        ("another verb", "docker exec c alpine:3", &[]),
        ("build", "docker build -t alpine:3 .", &[]),
        ("the image that the script builds", "docker build -t tool:ci .\ndocker run --rm tool:ci", &[]),
        (
            "the image that the script builds with --tag",
            "docker buildx build --tag=ghcr.io/o/tool:ci --load .\ndocker run ghcr.io/o/tool:ci",
            &[],
        ),
        ("the image that the script tags", "docker tag a b\ndocker run b", &[]),
        ("the same image run as a terminal is still an image", "docker run -t alpine:3", &["alpine:3"]),
        (
            "an image that another command gets as an argument",
            "./utils/docker/build.sh --amd64 app:localbuild\ndocker run --rm app:localbuild",
            &[],
        ),
        ("an image that is pushed", "docker push ghcr.io/o/app:ci\ndocker run ghcr.io/o/app:ci", &[]),
        ("another image next to the one of a build", "docker build -t app:ci .\ndocker run alpine:3", &["alpine:3"]),
        ("loaded images", "docker load -i image.tar\ndocker run alpine:3", &[]),
        ("not docker", "echo docker run alpine:3", &[]),
        ("a comment", "# docker run alpine:3\ntrue", &[]),
    ];
    for (name, script, want) in tests {
        let got = findings(&images_cfg(""), &run_workflow(script));
        assert_eq!(got.len(), want.len(), "{name}: want {want:?}, got {got:?}");
        for (g, w) in got.iter().zip(want.iter()) {
            assert!(
                g.contains(&format!("image \"{w}\" of \"docker "))
                    || g.contains(&format!("image \"{w}\" of \"podman ")),
                "{name}: want the image {w:?}, got {g:?}"
            );
        }
    }

    for action in [
        "docker/build-push-action",
        "useblacksmith/build-push-action",
        "depot/build-push-action",
        "warpbuilds/build-push-action",
    ] {
        let src = format!(
            "on: push\njobs:\n  a:\n    runs-on: ubuntu-latest\n    steps:\n      - uses: {action}@v6\n        with:\n          tags: |\n            ghcr.io/o/app:test\n          load: true\n      - run: docker run ghcr.io/o/app:test\n"
        );
        assert!(findings(&images_cfg(""), &src).is_empty(), "{action}");
    }

    // the workflow of #327 under the default profile
    let src = std::fs::read_to_string(format!(
        "{}/../../testdata/unpinned_images/build_push_fork.yaml",
        env!("CARGO_MANIFEST_DIR")
    ))
    .unwrap();
    assert!(lint("", &src).is_empty());

    let src = "on: push\njobs:\n  a:\n    runs-on: ubuntu-latest\n    steps:\n      - uses: example/not-a-build-action@v1\n        with:\n          tags: app:ci\n      - run: docker run --rm app:ci true\n";
    let got = findings(&images_cfg(""), src);
    assert!(got.len() == 1 && got[0].contains("image \"app:ci\" of \"docker run\""), "{got:?}");

    // the position is the image
    let errs = lint(&images_cfg(""), &run_workflow("echo start\ndocker run --rm alpine:3 true"));
    assert_eq!(errs.iter().map(|e| (e.line, e.column)).collect::<Vec<_>>(), [(8, 27)]);

    // Each job runs on a runner of its own, so only the images which its own steps build or load are local (#327)
    let two_jobs = "on: push\njobs:\n  build:\n    runs-on: ubuntu-latest\n    steps:\n%s\n  use:\n    runs-on: ubuntu-latest\n    steps:\n      - run: docker run --rm app:ci true\n";
    for steps in [
        "      - uses: docker/build-push-action@v7\n        with:\n          context: .\n          load: true\n          tags: app:ci",
        "      - run: docker build -t app:ci .",
        "      - run: docker tag base app:ci",
        "      - run: docker load -i app.tar",
        "      - uses: docker/bake-action@v6",
    ] {
        let got = findings(&images_cfg(""), &two_jobs.replacen("%s", steps, 1));
        assert!(got.len() == 1 && got[0].contains("image \"app:ci\" of \"docker run\""), "{steps}: {got:?}");
    }
    let src = two_jobs.replacen("%s", "      - run: docker build -t app:ci .", 1)
        + "  again:\n    runs-on: ubuntu-latest\n    steps:\n      - run: docker build -t app:ci .\n      - run: docker run --rm app:ci true\n";
    let errs = lint(&images_cfg(""), &src);
    assert_eq!(errs.iter().map(|e| e.line).collect::<Vec<_>>(), [10]);
}

#[test]
fn policies() {
    const OPTS: &str = "    policies:\n      \"ghcr.io/my-org/*\": tag-pin\n      \"registry.example.com/*\": any\n      \"docker.io/library/*\": hash-pin\n      \"node:20\": any\n";
    let tests = [
        ("default, a tag", "", "alpine:3", true),
        ("tag-pin accepts a tag", OPTS, "ghcr.io/my-org/tool:1", false),
        ("tag-pin rejects latest", OPTS, "ghcr.io/my-org/tool:latest", true),
        ("tag-pin rejects no tag", OPTS, "ghcr.io/my-org/tool", true),
        ("nested path", OPTS, "ghcr.io/my-org/team/tool:1", false),
        ("another org", OPTS, "ghcr.io/other/tool:1", true),
        ("any", OPTS, "registry.example.com/team/tool", false),
        ("hash-pin of Docker Hub", OPTS, "alpine:3", true),
        ("hash-pin of Docker Hub with a registry", OPTS, "docker.io/library/alpine:3", true),
        ("a pattern with a tag wins over the registry", OPTS, "node:20", false),
        ("another tag of it", OPTS, "node:22", true),
        (
            "policy of * and require-digest",
            "    require-digest: false\n    policies:\n      \"*\": hash-pin\n",
            "alpine:3",
            true,
        ),
        ("require-digest false", "    require-digest: false\n", "alpine:3", false),
        ("require-digest false still rejects latest", "    require-digest: false\n", "alpine:latest", true),
        (
            "a policy of a pattern wins over require-digest",
            "    require-digest: false\n    policies:\n      \"alpine\": hash-pin\n",
            "alpine:3",
            true,
        ),
        ("case", "    policies:\n      \"GHCR.io/My-Org/*\": any\n", "ghcr.io/my-org/tool", false),
    ];
    for (name, cfg, image, want) in tests {
        let src = format!(
            "on: push\njobs:\n  a:\n    runs-on: ubuntu-latest\n    container: {image}\n    steps:\n      - run: echo\n"
        );
        let got = findings(&images_cfg(cfg), &src);
        assert_eq!(!got.is_empty(), want, "{name}: {got:?}");
        let got = findings(&images_cfg(cfg), &run_workflow(&format!("docker run {image}")));
        assert_eq!(!got.is_empty(), want, "{name} (script): {got:?}");
    }
    for cfg in [
        "    policies:\n      \"*\": nope\n",
        "    policies:\n      \"a b\": any\n",
        "    policies:\n      \"\": any\n",
    ] {
        assert!(jactionlint_config::parse_config(images_cfg(cfg).as_bytes()).is_err(), "{cfg}");
    }
}

#[test]
fn containers_and_matrices() {
    let src = "on: push\njobs:\n  a:\n    runs-on: ubuntu-latest\n    strategy:\n      matrix:\n        pg: ['15', '16']\n        img: ['alpine:3', 'busybox']\n    container: ${{ matrix.img }}\n    services:\n      db:\n        image: postgres:${{ matrix.pg }}\n      x:\n        image: ${{ vars.REG }}/tool:1.2\n      y:\n        image: ${{ vars.IMAGE }}\n    steps:\n      - run: echo\n";
    let got: Vec<String> =
        lint(&images_cfg(""), src).into_iter().map(|e| format!("{}:{}: {}", e.line, e.column, e.message)).collect();
    assert_eq!(
        got,
        [
            "8:15: container image \"alpine:3\" is pinned by a tag, which can be moved to another image. pin it to a digest like \"alpine:3@sha256:{digest}\"",
            "8:27: container image \"busybox\" has no tag, so the registry decides which image is pulled (\"latest\"). pin it to a digest like \"busybox@sha256:{digest}\"",
            "12:16: image \"postgres:15\" of service \"db\" is pinned by a tag, which can be moved to another image. pin it to a digest like \"postgres:15@sha256:{digest}\"",
            "12:16: image \"postgres:16\" of service \"db\" is pinned by a tag, which can be moved to another image. pin it to a digest like \"postgres:16@sha256:{digest}\"",
            "14:16: image \"${{ vars.REG }}/tool:1.2\" of service \"x\" is not pinned by a digest: it ends with \"/tool:1.2\" after the expression, so no value of the expression can add the digest. pin it to a digest like \"image:tag@sha256:{digest}\"",
        ]
    );
    // pedantic: the expressions which are only known at run time
    let got = findings(&images_cfg("    pedantic: true\n"), src);
    assert_eq!(got.len(), 6, "{got:?}");
    assert!(
        got.iter().any(|m| m.contains("\"${{ vars.IMAGE }}\" of service \"y\" comes from an expression")),
        "{got:?}"
    );

    let action = "name: a\ndescription: d\nruns:\n  using: docker\n  image: docker://alpine:3\n";
    let (w, errs) = jactionlint_workflow::parse_action(action);
    assert!(errs.is_empty(), "{errs:?}");
    let mut r = RuleUnpinnedImages::new();
    let mut v = Visitor::new();
    v.add_pass(&mut r);
    v.visit(&w.unwrap()).unwrap();
    let errs = r.base.take_errs();
    assert_eq!(errs.len(), 1);
    assert!(
        errs[0].message.starts_with("image \"alpine:3\" of this Docker action is pinned by a tag"),
        "{}",
        errs[0].message
    );
}
