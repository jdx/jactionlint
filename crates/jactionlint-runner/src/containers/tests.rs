//! The pure functions of containers.go and jobcontainer.go (`TestContainerOptionsAreFiltered` of
//! containers_test.go and more). The tests that run jobs against a fake engine are in tests/containers.

use std::collections::BTreeMap;
use std::sync::Arc;

use super::*;
use crate::sandbox::{Net, POLICY_VERSION, Policy};

#[test]
fn container_options_are_filtered() {
    for (opts, want) in [
        ("--privileged", "--privileged is refused"),
        ("--cap-add SYS_ADMIN", "--cap-add is refused"),
        ("-v /:/host", "-v is refused"),
        ("-v/etc:/etc", "-v is refused"),
        ("--volume=/home:/h", "--volume is refused"),
        ("--network=host", "--network is refused"),
        ("--net host", "--net is refused"),
        ("--pid host", "--pid is refused"),
        ("--device /dev/kvm", "--device is refused"),
        ("--security-opt seccomp=unconfined", "--security-opt is refused"),
        ("--userns host", "--userns is refused"),
        ("--mount type=bind,src=/,dst=/m", "--mount is refused"),
        ("-p 80:80", "-p is refused"),
        ("--name evil", "--name is refused"),
        ("--surprise", "not on the list"),
        ("--memory", "needs a value"),
    ] {
        match parse_options(opts, false) {
            Err(err) if err.contains(want) => {}
            r => panic!("{opts:?}: {r:?}, want {want:?}"),
        }
    }
    let got = parse_options(
        "--init --user 1000:1000 -m512m --health-cmd 'pg_isready -U postgres' --health-interval=5s --cpus 1.5 -e FOO=bar",
        false,
    )
    .unwrap();
    assert_eq!(
        got.join("|"),
        "--init|--user|1000:1000|-m512m|--health-cmd|pg_isready -U postgres|--health-interval=5s|--cpus|1.5|-e|FOO=bar"
    );
    let got = parse_options("--privileged -v /:/h", true).unwrap();
    assert_eq!(got.len(), 3, "unsafe: {got:?}");
}

#[test]
fn option_messages() {
    assert_eq!(
        parse_options("--privileged", false).unwrap_err(),
        "the container option --privileged is refused: it gives the container the capabilities of root on this machine (--unsafe-container-options allows it) (jactionlint run --explain container-option-refused)"
    );
    assert_eq!(
        parse_options("--surprise=1", false).unwrap_err(),
        "the container option --surprise is not on the list of options that jactionlint passes through (--unsafe-container-options allows any option)"
    );
    assert_eq!(parse_options("--cpus", false).unwrap_err(), "the container option --cpus needs a value");
    assert_eq!(parse_options("--cpus 'x", false).unwrap_err(), r#"options "--cpus 'x": invalid command line string"#);
    assert_eq!(parse_options("  \t", false).unwrap(), Vec::<String>::new());
    // a short option glued to a value is passed only when it takes one
    assert_eq!(parse_options("-uroot", false).unwrap(), ["-uroot"]);
    assert!(parse_options("-it", false).unwrap_err().contains("-it is not on the list"));
    // an option whose second character is not ASCII is refused, as in v2, whose w[:2] cuts bytes
    assert_eq!(
        parse_options("-é", false).unwrap_err(),
        "the container option -é is not on the list of options that jactionlint passes through (--unsafe-container-options allows any option)"
    );
    assert!(parse_options("-éx=1", false).unwrap_err().contains("-éx is not on the list"));
}

#[test]
fn env_options_need_a_value() {
    // without =VALUE the engine copies the variable from the environment of jactionlint
    for opts in [
        "-e GITHUB_TOKEN",
        "--env GITHUB_TOKEN",
        "--env=GITHUB_TOKEN",
        "-e=GITHUB_TOKEN",
        "-eGITHUB_TOKEN",
        "-e 'AWS_*'",
    ] {
        match parse_options(opts, false) {
            Err(err) if err.contains("is refused: without =VALUE") => {}
            r => panic!("{opts:?}: {r:?}"),
        }
    }
    assert_eq!(
        parse_options("-e GITHUB_TOKEN", false).unwrap_err(),
        "the container option -e GITHUB_TOKEN is refused: without =VALUE the container engine copies GITHUB_TOKEN from the environment of jactionlint; write -e GITHUB_TOKEN=VALUE (--unsafe-container-options allows it) (jactionlint run --explain container-option-refused)"
    );
    for opts in ["-e A=1", "--env A=", "--env=A=1", "-e=A=1", "-eA=1", "-e A=b=c"] {
        assert_eq!(parse_options(opts, false).unwrap().concat(), opts.replace(' ', ""), "{opts:?}");
    }
    // other options with = in their value are not affected
    assert_eq!(parse_options("--label=a --hostname h", false).unwrap(), ["--label=a", "--hostname", "h"]);
    assert_eq!(parse_options("-e GITHUB_TOKEN", true).unwrap(), ["-e", "GITHUB_TOKEN"]);
}

#[test]
fn shell_words() {
    let ok = |s: &str| shellwords::parse(s).unwrap();
    assert_eq!(ok(""), Vec::<String>::new());
    assert_eq!(ok("  a  b\tc\n"), ["a", "b", "c"]);
    assert_eq!(ok(r#"a "b c" 'd e' f\ g"#), ["a", "b c", "d e", "f g"]);
    assert_eq!(ok(r#"'' "" x"#), ["", "", "x"]);
    assert_eq!(ok(r#"'a\b' "a\"b""#), [r"a\b", r#"a"b"#]);
    assert_eq!(ok("a$(b c)d"), ["a$(b c)d"]);
    assert_eq!(ok("a `b c` d"), ["a", "`b c`", "d"]);
    // the line ends at a control operator
    assert_eq!(ok("a b; c d"), ["a", "b"]);
    assert_eq!(ok("a | b"), ["a"]);
    assert_eq!(ok("a 'x;y' && b"), ["a", "x;y"]);
    // a redirect drops a word of digits before it
    assert_eq!(ok("a 2>x"), ["a"]);
    assert_eq!(ok("a b>x"), ["a", "b"]);
    for bad in ["'a", "\"a", "a\\", "a (b)", "`a", "$(a"] {
        assert_eq!(shellwords::parse(bad), Err("invalid command line string".to_string()), "{bad:?}");
    }
}

#[test]
fn images_for_labels() {
    let labels = |l: &[&str]| l.iter().map(|s| s.to_string()).collect::<Vec<_>>();
    let mut images = BTreeMap::new();
    assert_eq!(image_for_labels(&labels(&["ubuntu-latest"]), "x:1", &images).unwrap(), "x:1");
    assert_eq!(
        image_for_labels(&labels(&["self-hosted", "Ubuntu-22.04"]), "", &images).unwrap(),
        "ubuntu:22.04@sha256:076e7bf82319619f28dd0aa9c02ab34b055ad37100395b4f49a2ffba04fb5e11"
    );
    images.insert("ubuntu-22.04".to_string(), "alpine@sha256:c".to_string());
    images.insert("big".to_string(), "big:1".to_string());
    assert_eq!(image_for_labels(&labels(&["ubuntu-22.04"]), "", &images).unwrap(), "alpine@sha256:c");
    // an image of --image wins over the default of an earlier label
    assert_eq!(image_for_labels(&labels(&["ubuntu-latest", "BIG"]), "", &images).unwrap(), "big:1");
    assert_eq!(
        image_for_labels(&labels(&["ubuntu-18.04", "x"]), "", &images).unwrap_err(),
        "there is no default image for runs-on ubuntu-18.04, x; pass --image ubuntu-18.04,x=IMAGE or --container=IMAGE"
    );
}

#[test]
fn image_trust() {
    assert!(pinned("a@sha256:00"));
    assert!(!pinned("a:1"));
    assert!(check_image_trust("a@sha256:00", false).is_ok());
    assert!(check_image_trust("a:1", true).is_ok());
    assert_eq!(
        check_image_trust("a:1", false).unwrap_err(),
        "the image a:1 is not pinned by digest. Pulling an image runs someone else's code, so jactionlint run only does it for name@sha256:… references; pass --trust-images (or --trust-actions) to pull a:1 anyway (jactionlint run --explain unpinned-image)"
    );
}

#[test]
fn hardening_args() {
    assert_eq!(
        hardening().join(" "),
        "--cap-drop=ALL --security-opt no-new-privileges --cap-add CHOWN --cap-add DAC_OVERRIDE --cap-add FOWNER --cap-add FSETID --cap-add KILL --cap-add SETGID --cap-add SETUID --cap-add SETPCAP --cap-add NET_BIND_SERVICE"
    );
}

#[test]
fn remapped_env() {
    let mounts = [("/r/work", "/github/workspace"), ("/r", "/root"), ("/r/work/sub", "/sub")]
        .map(|(a, b)| (a.to_string(), b.to_string()));
    let env: Vec<String> =
        ["A=/r/work", "B=/r/work/x", "C=/r/workx", "D=/r/work/sub/y", "E=/rx", "F=/r", "NOEQ", "G=rel/r/work"]
            .map(String::from)
            .into();
    assert_eq!(
        remap_env(&env, &mounts),
        [
            "A=/github/workspace",
            "B=/github/workspace/x",
            "C=/root/workx",
            "D=/sub/y",
            "E=/rx",
            "F=/root",
            "NOEQ",
            "G=rel/r/work"
        ]
    );
}

#[test]
fn env_files() {
    let dir = std::env::temp_dir().join(format!("jactionlint-envargs-{}", std::process::id()));
    std::fs::create_dir_all(&dir).unwrap();
    let d = dir.to_string_lossy().into_owned();
    let env: Vec<String> = ["A=1", "=x", "NOEQ", "B=two\nlines", "C=", "D=a=b", "E=cr\r"].map(String::from).into();
    let (args, client) = env_args(&d, "x.env", &env).unwrap();
    let p = format!("{d}/x.env");
    assert_eq!(args, ["--env-file", &p, "-e", "B", "-e", "E"]);
    assert_eq!(client, ["B=two\nlines", "E=cr\r"]);
    assert_eq!(std::fs::read_to_string(&p).unwrap(), "A=1\nC=\nD=a=b\n");
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        assert_eq!(std::fs::metadata(&p).unwrap().permissions().mode() & 0o777, 0o600);
    }
    // nothing for the file: no file and no --env-file
    let (args, client) = env_args(&d, "y.env", &["M=a\nb".to_string()]).unwrap();
    assert_eq!((args, client), (vec!["-e".to_string(), "M".to_string()], vec!["M=a\nb".to_string()]));
    assert!(!std::path::Path::new(&format!("{d}/y.env")).exists());
    // a link that a step in the container left at the path is replaced, not written through
    #[cfg(unix)]
    {
        let victim = dir.join("victim");
        std::fs::write(&victim, "keep").unwrap();
        std::fs::remove_file(&p).unwrap();
        std::os::unix::fs::symlink(&victim, &p).unwrap();
        env_args(&d, "x.env", &["A=1".to_string()]).unwrap();
        assert_eq!(std::fs::read_to_string(&victim).unwrap(), "keep");
        assert_eq!(std::fs::read_to_string(&p).unwrap(), "A=1\n");
    }
    std::fs::remove_dir_all(&dir).unwrap();
}

/// A value with a line break travels in the environment of the engine's client, on this machine: it is refused for a
/// name that the client, its loader or its runtime reads, and allowed for any other. A single-line value goes in the
/// env file, which only the container reads, whatever its name.
#[test]
fn multiline_values_stay_off_names_the_client_reads() {
    let dir = std::env::temp_dir().join(format!("jactionlint-envargs-client-{}", std::process::id()));
    std::fs::create_dir_all(&dir).unwrap();
    let d = dir.to_string_lossy().into_owned();
    for name in [
        "LD_PRELOAD",
        "ld_preload",
        "LD_AUDIT",
        "DYLD_INSERT_LIBRARIES",
        "GCONV_PATH",
        "GLIBC_TUNABLES",
        "DOCKER_HOST",
        "DOCKER_CONFIG",
        "CONTAINERS_CONF",
        "CONTAINER_HOST",
        "XDG_CONFIG_HOME",
        "HOME",
        "PATH",
        "TMPDIR",
        "GODEBUG",
        "HTTPS_PROXY",
        "http_proxy",
        "OPENSSL_CONF",
        "SSL_CERT_FILE",
    ] {
        let kv = format!("{name}=/tmp/payload.so:\n");
        let err = env_args(&d, "c.env", &[kv]).expect_err(name);
        assert!(err.contains(name) && err.contains("line break"), "{name}: {err}");
        // on one line it is only the container's
        let (args, client) = env_args(&d, "c.env", &[format!("{name}=x")]).unwrap();
        assert!(client.is_empty() && args[0] == "--env-file", "{name}: {args:?}");
    }
    let env: Vec<String> = ["SSH_PRIVATE_KEY=-----BEGIN\nkey\n", "SSL_CERT=a\nb", "CERT=a\nb"].map(String::from).into();
    let (args, client) = env_args(&d, "c.env", &env).unwrap();
    assert_eq!(args, ["-e", "SSH_PRIVATE_KEY", "-e", "SSL_CERT", "-e", "CERT"]);
    assert_eq!(client, env);
    // nor through a step of a job container
    let pol = Policy { argv: vec!["true".into()], env: vec!["LD_PRELOAD=/tmp/x.so:\n".into()], ..Policy::default() };
    assert!(container(Vec::new()).exec_policy(&pol, "/w").is_err());
    std::fs::remove_dir_all(&dir).unwrap();
}

#[test]
fn ports() {
    let got = parse_ports(
        "{\"5432/tcp\":[{\"HostIp\":\"127.0.0.1\",\"HostPort\":\"49153\"}],\"53/udp\":[{\"hostport\":\"1053\"}],\"80/tcp\":null,\"81/tcp\":[]}\n",
    );
    assert_eq!(
        got,
        BTreeMap::from([("5432".to_string(), "49153".to_string()), ("53".to_string(), "1053".to_string())])
    );
    assert!(parse_ports("").is_empty());
    assert!(parse_ports("null").is_empty());
    assert!(parse_ports(r#"{"1/tcp":[{"HostPort":1}],"2/tcp":[{"HostPort":"2"}]}"#).is_empty());
}

fn container(services: Vec<ServiceContainer>) -> JobContainer {
    JobContainer {
        eng: Arc::new(CtrEngine { bin: "/usr/bin/docker".into(), kind: "docker".into() }),
        name: "jactionlint-1-1-job".into(),
        network: "jactionlint-1-1-net".into(),
        image: "img".into(),
        image_env: Vec::new(),
        services,
        root: false,
        in_container: true,
        env_dir: std::env::temp_dir().to_string_lossy().into_owned(),
        mounts: Vec::new(),
    }
}

#[test]
fn job_context() {
    let jc = container(vec![ServiceContainer {
        id: "pg".into(),
        name: "jactionlint-1-1-svc-pg".into(),
        image: "postgres".into(),
        ports: BTreeMap::from([("5432".to_string(), "49153".to_string())]),
    }]);
    let v = jc.job_context("success");
    assert_eq!(
        crate::value::go_json(&v).unwrap(),
        r#"{"container":{"id":"jactionlint-1-1-job","network":"jactionlint-1-1-net"},"services":{"pg":{"id":"jactionlint-1-1-svc-pg","network":"jactionlint-1-1-net","ports":{"5432":"49153"}}},"status":"success"}"#
    );
}

#[test]
fn exec_policy() {
    let jc = container(Vec::new());
    let pol = Policy {
        argv: vec!["bash".into(), "-e".into(), "s.sh".into()],
        env: vec!["A=1".into(), "B=x\ny".into()],
        dir: "/w".into(),
        net: Net::None,
        ..Policy::default()
    };
    let got = jc.exec_policy(&pol, "/w/sub").unwrap();
    assert_eq!(got.version, POLICY_VERSION);
    assert_eq!(got.net, Net::Open);
    assert_eq!(got.dir, "");
    assert_eq!(&got.argv[..5], ["/usr/bin/docker", "exec", "-i", "-w", "/w/sub"]);
    assert_eq!(got.argv[5], "--env-file");
    let file = got.argv[6].clone();
    assert!(file.contains("exec-") && file.ends_with(".env"), "{file}");
    assert_eq!(&got.argv[7..], ["-e", "B", "jactionlint-1-1-job", "bash", "-e", "s.sh"]);
    assert_eq!(got.env.last().map(String::as_str), Some("B=x\ny"));
    assert_eq!(std::fs::read_to_string(&file).unwrap(), "A=1\n");
    std::fs::remove_file(&file).unwrap();
}

/// Steps of one job that start at the same time (`parallel`, a background step) each get an env file of their own,
/// with their own environment, even within one tick of the clock.
#[test]
fn exec_policy_env_files_are_per_call() {
    let jc = Arc::new(container(Vec::new()));
    let handles: Vec<_> = (0..16)
        .map(|i| {
            let jc = Arc::clone(&jc);
            std::thread::spawn(move || {
                let pol = Policy { argv: vec!["true".into()], env: vec![format!("STEP={i}")], ..Policy::default() };
                (i, jc.exec_policy(&pol, "/w").unwrap().argv[6].clone())
            })
        })
        .collect();
    let mut seen = std::collections::BTreeSet::new();
    for h in handles {
        let (i, file) = h.join().unwrap();
        assert!(seen.insert(file.clone()), "two calls share {file}");
        assert_eq!(std::fs::read_to_string(&file).unwrap(), format!("STEP={i}\n"), "{file}");
    }
    for file in seen {
        std::fs::remove_file(file).unwrap();
    }
}

#[test]
fn engine_detection() {
    assert_eq!(
        CtrEngine::detect("no-such-engine-installed").unwrap_err(),
        r#"the container engine "no-such-engine-installed" is not installed"#
    );
    #[cfg(unix)]
    {
        let e = CtrEngine::detect("/bin/sh").unwrap();
        assert_eq!((e.bin.as_str(), e.kind.as_str()), ("/bin/sh", "docker"));
        // the errors of the engine carry its standard error, or the exit status
        let ctx = Context::background();
        assert_eq!(e.output(&ctx, &["-c", "echo out"]).unwrap(), "out\n");
        assert_eq!(e.output(&ctx, &["-c", "echo bad >&2; exit 3"]).unwrap_err(), "sh -c: bad");
        assert_eq!(e.output(&ctx, &["-c", "exit 3"]).unwrap_err(), "sh -c: exit status 3");
        assert_eq!(e.output(&ctx, &["-c", "kill -9 $$"]).unwrap_err(), "sh -c: signal: killed");
        let c = ctx.with_timeout(std::time::Duration::from_millis(100));
        let start = std::time::Instant::now();
        // exec: like Go, the engine is waited for until its output is closed, which a child of sh would keep open
        assert_eq!(e.output(&c, &["-c", "exec sleep 30"]).unwrap_err(), "sh -c: signal: killed");
        assert!(start.elapsed() < std::time::Duration::from_secs(10));
        assert_eq!(e.output(&c, &["-c", "true"]).unwrap_err(), "sh -c: context deadline exceeded");
    }
}

/// `TestNodeOnHostPathStaysOnTheHost`: a node found on the PATH of this machine is never given to a container job,
/// even one of this machine's platform.
#[cfg(unix)]
#[test]
fn node_on_host_path_stays_on_the_host() {
    use std::os::unix::fs::PermissionsExt;
    let script = |p: &std::path::Path, body: &str| {
        std::fs::create_dir_all(p.parent().unwrap()).unwrap();
        std::fs::write(p, body).unwrap();
        std::fs::set_permissions(p, std::fs::Permissions::from_mode(0o755)).unwrap();
    };
    let root = std::env::temp_dir().join(format!("jactionlint-hostnode-{}", std::process::id()));
    let (path_dir, tools) = (root.join("path"), root.join("tools"));
    script(&path_dir.join("node"), "#!/bin/sh\necho v22.1.0\n");
    let host = crate::platform::host_platform();
    let arch_dir = tools.join("node").join("22.2.0").join(host.node_arch());
    let cached = arch_dir.join("bin").join("node");
    script(&cached, "#!/bin/sh\necho v22.2.0\n");
    std::fs::write(arch_dir.join(".jactionlint-complete"), "").unwrap();
    let ctx = Context::background();
    let np = crate::node::NodeProvider::new();
    let target = |host_job| crate::node::NodeTarget { tools: tools.clone(), plat: host.clone(), host: host_job };
    let got = np.ensure(&ctx, &target(true), 22, &[&path_dir], &mut crate::node::node_version_of, &mut |_: &str| {});
    assert_eq!(got.unwrap(), path_dir.join("node"), "host job");
    let none: [&std::path::Path; 0] = [];
    let got = np.ensure(&ctx, &target(false), 22, &none, &mut crate::node::node_version_of, &mut |_: &str| {});
    assert_eq!(got.unwrap(), cached, "container job: want the tool cache's");
    std::fs::remove_dir_all(&root).unwrap();
}

/// A `chown` that outlives its deadline does not use up the time of the removals: the services, the job container
/// and the network are still removed, each with a deadline of its own.
#[cfg(unix)]
#[test]
fn stop_removes_after_a_hung_chown() {
    use std::os::unix::fs::PermissionsExt;
    let root = std::env::temp_dir().join(format!("jactionlint-stop-{}", crate::fetch::random_suffix()));
    std::fs::create_dir_all(&root).unwrap();
    let (bin, log) = (root.join("engine"), root.join("log"));
    let body = format!("#!/bin/sh\necho \"$*\" >> '{}'\nif [ \"$1\" = exec ]; then exec sleep 30; fi\n", log.display());
    std::fs::write(&bin, body).unwrap();
    std::fs::set_permissions(&bin, std::fs::Permissions::from_mode(0o755)).unwrap();
    let svc = |id: &str| ServiceContainer {
        id: id.into(),
        name: format!("jactionlint-1-1-svc-{id}"),
        image: "redis".into(),
        ports: BTreeMap::new(),
    };
    let mut jc = container(vec![svc("a"), svc("b")]);
    jc.eng = Arc::new(CtrEngine { bin: bin.to_string_lossy().into_owned(), kind: "docker".into() });
    jc.mounts = vec![(root.to_string_lossy().into_owned(), "/w".into())];

    let start = std::time::Instant::now();
    // with one deadline shared by all, the chown would use it up and no removal would start
    jc.stop_within(&Context::background(), std::time::Duration::from_secs(1));
    assert!(start.elapsed() < std::time::Duration::from_secs(10), "{:?}", start.elapsed());
    let got = std::fs::read_to_string(&log).unwrap();
    let mut want = vec![
        "rm -f -v jactionlint-1-1-svc-a",
        "rm -f -v jactionlint-1-1-svc-b",
        "rm -f -v jactionlint-1-1-job",
        "network rm jactionlint-1-1-net",
    ];
    if super::uid_gid().0 != 0 {
        want.insert(0, "exec jactionlint-1-1-job chown -R");
    }
    let lines: Vec<&str> = got.lines().collect();
    assert_eq!(lines.len(), want.len(), "{got}");
    for (l, w) in lines.iter().zip(&want) {
        assert!(l.starts_with(w), "{l:?} is not {w:?}\n{got}");
    }
    std::fs::remove_dir_all(&root).unwrap();
}
