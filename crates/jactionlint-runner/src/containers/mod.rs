//! Containers (containers.go, jobcontainer.go, dockeraction.go): the container engine, the job container and its
//! services, and Docker actions.

mod docker;
mod job;
pub(crate) mod shellwords;
#[cfg(test)]
mod tests;

use std::collections::BTreeMap;
use std::io::Read;
use std::process::{Command, Stdio};
use std::time::Duration;

use jactionlint_core::gofmt::go_quote;

pub(crate) use self::job::StopGuard;
pub use self::job::{JobContainer, ServiceContainer, parse_ports};
use crate::ctx::Context;
use crate::explain::explain_ref;
use crate::platform::{Platform, parse_platform};
use crate::util::{base, is_abs, join2, lower};

/// `ctrEngine`: the container engine (the docker or podman command line). It is used only for a job or a step that
/// asks for a container, or for every Linux job under --container.
#[derive(Debug, Clone)]
pub struct CtrEngine {
    pub bin: String,
    /// docker or podman.
    pub kind: String,
}

impl CtrEngine {
    /// `detectEngine`: finds the engine: the one named by --container-engine, otherwise docker, otherwise podman.
    pub fn detect(pref: &str) -> Result<CtrEngine, String> {
        let names: Vec<&str> = if pref.is_empty() { vec!["docker", "podman"] } else { vec![pref] };
        for n in names {
            if let Some(p) = look_path(n) {
                let kind = if base(&p).contains("podman") { "podman" } else { "docker" };
                return Ok(CtrEngine { bin: p, kind: kind.to_string() });
            }
        }
        if !pref.is_empty() {
            return Err(format!("the container engine {} is not installed", go_quote(pref)));
        }
        Err("no container engine found (docker or podman)".to_string())
    }

    /// `output`: runs the engine and returns its standard output; an error carries the standard error.
    pub fn output(&self, ctx: &Context, args: &[&str]) -> Result<String, String> {
        self.output_v(ctx, &args.iter().map(|s| s.to_string()).collect::<Vec<_>>())
    }

    /// `output` with owned arguments.
    pub(crate) fn output_v(&self, ctx: &Context, args: &[String]) -> Result<String, String> {
        self.output_env(ctx, args, &[])
    }

    /// `output_v` with variables (`NAME=VALUE`) added to the environment of the engine.
    pub(crate) fn output_env(&self, ctx: &Context, args: &[String], env: &[String]) -> Result<String, String> {
        let mut cmd = Command::new(&self.bin);
        cmd.args(args);
        for kv in env {
            if let Some((k, v)) = kv.split_once('=') {
                cmd.env(k, v);
            }
        }
        let (out, errb, r) = run_ctx(ctx, cmd);
        if let Err(err) = r {
            let mut msg = String::from_utf8_lossy(&errb).trim().to_string();
            if msg.is_empty() {
                msg = err;
            }
            return Err(format!("{} {}: {msg}", base(&self.bin), args.first().map_or("", String::as_str)));
        }
        Ok(String::from_utf8_lossy(&out).into_owned())
    }

    /// `available`: whether the engine answers (the daemon runs).
    pub fn available(&self, ctx: &Context) -> Result<(), String> {
        self.output(ctx, &["version", "--format", "{{.Server.Version}}"])
            .map(|_| ())
            .map_err(|err| format!("the container engine does not answer: {err}"))
    }

    /// `pull`: makes the image available locally. A digest-pinned image that is already there is not pulled again.
    pub(crate) fn pull(&self, ctx: &Context, image: &str, platform: &str, say: &dyn Fn(&str)) -> Result<(), String> {
        if pinned(image) && self.output(ctx, &["image", "inspect", image]).is_ok() {
            return Ok(());
        }
        say(&format!("pulling {image}"));
        let mut args = vec!["pull", "-q"];
        if !platform.is_empty() {
            args.extend(["--platform", platform]);
        }
        args.push(image);
        self.output(ctx, &args).map(|_| ())
    }

    /// `imageEnv`: the environment of the image (PATH and the like).
    pub(crate) fn image_env(&self, ctx: &Context, image: &str) -> Vec<String> {
        let Ok(out) = self.output(ctx, &["image", "inspect", "--format", "{{json .Config.Env}}", image]) else {
            return Vec::new();
        };
        // json.Unmarshal into a []string keeps the strings of an array with an element of another type
        match serde_json::from_str::<serde_json::Value>(out.trim()) {
            Ok(serde_json::Value::Array(a)) => a.iter().filter_map(|v| v.as_str().map(str::to_string)).collect(),
            _ => Vec::new(),
        }
    }

    /// `imagePlatform`: the platform of a local image.
    pub(crate) fn image_platform(&self, ctx: &Context, image: &str) -> Result<Platform, String> {
        let out = self.output(ctx, &["image", "inspect", "--format", "{{.Os}}/{{.Architecture}}", image])?;
        parse_platform(&out)
    }
}

/// `exec.LookPath`: the executable of that name on PATH, or the file itself when the name has a separator.
fn look_path(name: &str) -> Option<String> {
    if name.contains('/') || (cfg!(windows) && name.contains('\\')) {
        return crate::shell::is_executable(name).then(|| name.to_string());
    }
    let path = std::env::var("PATH").unwrap_or_default();
    let sep = if cfg!(windows) { ';' } else { ':' };
    for d in path.split(sep) {
        let d = if d.is_empty() { "." } else { d };
        let mut cands = vec![join2(d, name)];
        if cfg!(windows) {
            cands.push(join2(d, &format!("{name}.exe")));
        }
        for p in cands {
            if crate::shell::is_executable(&p) {
                // Go refuses a match in a relative directory of PATH (exec.ErrDot)
                return is_abs(&p).then_some(p);
            }
        }
    }
    None
}

/// `exec.CommandContext(...).Run()` with captured output: the command is killed when the context ends. Returns the
/// standard output, the standard error and the error text of Go (`exit status 1`, `signal: killed`).
fn run_ctx(ctx: &Context, mut cmd: Command) -> (Vec<u8>, Vec<u8>, Result<(), String>) {
    if let Some(err) = ctx.err() {
        return (Vec::new(), Vec::new(), Err(err.to_string()));
    }
    cmd.stdin(Stdio::null()).stdout(Stdio::piped()).stderr(Stdio::piped());
    let mut child = match cmd.spawn() {
        Ok(c) => c,
        Err(e) => {
            let prog = cmd.get_program().to_string_lossy().into_owned();
            return (Vec::new(), Vec::new(), Err(format!("fork/exec {prog}: {}", crate::util::os_text(&e))));
        }
    };
    let reader = |r: Option<Box<dyn Read + Send>>| {
        std::thread::spawn(move || {
            let mut b = Vec::new();
            if let Some(mut r) = r {
                let _ = r.read_to_end(&mut b);
            }
            b
        })
    };
    let out_t = reader(child.stdout.take().map(|r| Box::new(r) as Box<dyn Read + Send>));
    let err_t = reader(child.stderr.take().map(|r| Box::new(r) as Box<dyn Read + Send>));
    let status = loop {
        match child.try_wait() {
            Ok(Some(st)) => break Ok(st),
            Ok(None) => {
                if ctx.wait(Duration::from_millis(5)) {
                    let _ = child.kill();
                    break child.wait();
                }
            }
            Err(e) => break Err(e),
        }
    };
    let out = out_t.join().unwrap_or_default();
    let errb = err_t.join().unwrap_or_default();
    let r = match status {
        Err(e) => Err(crate::util::os_text(&e)),
        Ok(st) if st.success() => Ok(()),
        Ok(st) => Err(exit_text(st)),
    };
    (out, errb, r)
}

/// The text of Go's `*exec.ExitError`.
fn exit_text(st: std::process::ExitStatus) -> String {
    #[cfg(unix)]
    {
        use std::os::unix::process::ExitStatusExt;
        if let Some(sig) = st.signal() {
            return format!("signal: {}", signal_name(sig));
        }
    }
    format!("exit status {}", st.code().unwrap_or(-1))
}

/// The names of signals as Go's `syscall.Signal.String` prints them.
#[cfg(unix)]
fn signal_name(sig: i32) -> String {
    match sig {
        libc::SIGHUP => "hangup".into(),
        libc::SIGINT => "interrupt".into(),
        libc::SIGQUIT => "quit".into(),
        libc::SIGABRT => "aborted".into(),
        libc::SIGKILL => "killed".into(),
        libc::SIGSEGV => "segmentation fault".into(),
        libc::SIGPIPE => "broken pipe".into(),
        libc::SIGTERM => "terminated".into(),
        n => format!("signal {n}"),
    }
}

/// `defaultImages`: the images that --container uses for the labels of GitHub's Linux runners. They are the
/// multi-architecture indexes of the official images, pinned by digest (read from the registry on 2026-10-30).
pub const DEFAULT_IMAGES: &[(&str, &str)] = &[
    ("ubuntu-22.04", "ubuntu:22.04@sha256:076e7bf82319619f28dd0aa9c02ab34b055ad37100395b4f49a2ffba04fb5e11"),
    ("ubuntu-22.04-arm", "ubuntu:22.04@sha256:076e7bf82319619f28dd0aa9c02ab34b055ad37100395b4f49a2ffba04fb5e11"),
    ("ubuntu-24.04", "ubuntu:24.04@sha256:fe81560990fae86dc4743202b2cb4d3df98d0bcf949173cecef15ce1127ef852"),
    ("ubuntu-24.04-arm", "ubuntu:24.04@sha256:fe81560990fae86dc4743202b2cb4d3df98d0bcf949173cecef15ce1127ef852"),
    ("ubuntu-latest", "ubuntu:24.04@sha256:fe81560990fae86dc4743202b2cb4d3df98d0bcf949173cecef15ce1127ef852"),
];

/// `imageForLabels`: the image of a job under --container: --container=IMAGE for everything, --image LABEL=IMAGE
/// per label, otherwise the default image of the label.
pub fn image_for_labels(
    labels: &[String],
    override_: &str,
    images: &BTreeMap<String, String>,
) -> Result<String, String> {
    if !override_.is_empty() {
        return Ok(override_.to_string());
    }
    for l in labels {
        if let Some(img) = images.get(&lower(l)) {
            return Ok(img.clone());
        }
    }
    for l in labels {
        let l = lower(l);
        if let Some((_, img)) = DEFAULT_IMAGES.iter().find(|(k, _)| *k == l) {
            return Ok(img.to_string());
        }
    }
    Err(format!(
        "there is no default image for runs-on {}; pass --image {}=IMAGE or --container=IMAGE",
        labels.join(", "),
        labels.join(",")
    ))
}

/// `pinned`: whether an image reference names a digest.
pub fn pinned(image: &str) -> bool {
    image.contains("@sha256:")
}

/// `checkImageTrust`: refuses an image that is not pinned by digest, unless the user trusts images.
pub fn check_image_trust(image: &str, trust: bool) -> Result<(), String> {
    if pinned(image) || trust {
        return Ok(());
    }
    Err(format!(
        "the image {image} is not pinned by digest. Pulling an image runs someone else's code, so jactionlint run only does it for name@sha256:… references; pass --trust-images (or --trust-actions) to pull {image} anyway{}",
        explain_ref("unpinned-image")
    ))
}

/// `allowedOptions`: the options passed through, and whether each takes a value. They limit resources, set health
/// checks and users; none widens what the container can reach.
const ALLOWED_OPTIONS: &[(&str, bool)] = &[
    ("--init", false),
    ("--read-only", false),
    ("--tty", false),
    ("-t", false),
    ("--interactive", false),
    ("-i", false),
    ("--no-healthcheck", false),
    ("--user", true),
    ("-u", true),
    ("--memory", true),
    ("-m", true),
    ("--memory-swap", true),
    ("--memory-reservation", true),
    ("--cpus", true),
    ("--cpu-shares", true),
    ("--cpuset-cpus", true),
    ("--shm-size", true),
    ("--hostname", true),
    ("--ulimit", true),
    ("--stop-signal", true),
    ("--stop-timeout", true),
    ("--pids-limit", true),
    ("--label", true),
    ("-l", true),
    ("--health-cmd", true),
    ("--health-interval", true),
    ("--health-timeout", true),
    ("--health-retries", true),
    ("--health-start-period", true),
    ("--health-start-interval", true),
    ("--env", true),
    ("-e", true),
    ("--dns", true),
    ("--add-host", true),
    ("--entrypoint", true),
];

/// `refusedOptions`: named so that the message can say why.
const REFUSED_OPTIONS: &[(&str, &str)] = &[
    ("--privileged", "it gives the container the capabilities of root on this machine"),
    ("--cap-add", "it adds Linux capabilities"),
    ("--device", "it gives the container a device of this machine"),
    ("--network", "the job network is set by jactionlint"),
    ("--net", "the job network is set by jactionlint"),
    ("--pid", "it shares the process namespace of this machine"),
    ("--ipc", "it shares the IPC namespace of this machine"),
    ("--uts", "it shares the host name namespace of this machine"),
    ("--userns", "it changes the user namespace"),
    ("--security-opt", "it changes the security profile"),
    ("--sysctl", "it changes kernel parameters"),
    ("--volume", "it mounts a path of this machine"),
    ("-v", "it mounts a path of this machine"),
    ("--mount", "it mounts a path of this machine"),
    ("--volumes-from", "it mounts the volumes of another container"),
    ("--cgroup-parent", "it changes the cgroup"),
    ("--publish", "use the ports: key to publish ports"),
    ("-p", "use the ports: key to publish ports"),
    ("--group-add", "it adds groups"),
    ("--name", "the container name is set by jactionlint"),
    ("--pull", "images are pulled by jactionlint under its pinning rule"),
    ("--runtime", "it changes the container runtime"),
];

fn allowed(name: &str) -> Option<bool> {
    ALLOWED_OPTIONS.iter().find(|(k, _)| *k == name).map(|(_, v)| *v)
}

fn refused(name: &str) -> Option<&'static str> {
    REFUSED_OPTIONS.iter().find(|(k, _)| *k == name).map(|(_, v)| *v)
}

/// `parseOptions`: turns the `options:` string of a container into arguments of docker run, refusing what could
/// widen the access of the container (unless unsafe is set).
pub fn parse_options(opts: &str, unsafe_: bool) -> Result<Vec<String>, String> {
    if crate::util::trim_space(opts).is_empty() {
        return Ok(Vec::new());
    }
    let words = shellwords::parse(opts).map_err(|err| format!("options {}: {err}", go_quote(opts)))?;
    if unsafe_ {
        return Ok(words);
    }
    let refuse = |name: &str, why: &str| {
        format!(
            "the container option {name} is refused: {why} (--unsafe-container-options allows it){}",
            explain_ref("container-option-refused")
        )
    };
    let mut out = Vec::new();
    let mut i = 0;
    while i < words.len() {
        let w = &words[i];
        let (name, has_eq) = match w.split_once('=') {
            Some((n, _)) => (n, true),
            None => (w.as_str(), false),
        };
        // short options glued to their value, such as -m512m or -v/a:/b. A second character that is not ASCII
        // makes no short option: v2's w[:2] cuts it into bytes that name no option either.
        let b = w.as_bytes();
        let short = if b.len() > 2 && b[0] == b'-' && b[1] != b'-' { w.get(..2).unwrap_or("") } else { "" };
        if let Some(why) = refused(name) {
            return Err(refuse(name, why));
        }
        if !short.is_empty()
            && let Some(why) = refused(short)
        {
            return Err(refuse(short, why));
        }
        let opt = allowed(name);
        if opt.is_none() && !short.is_empty() && allowed(short) == Some(true) {
            check_env_value(short, &w[2..])?;
            out.push(w.clone());
            i += 1;
            continue;
        }
        let Some(has_value) = opt else {
            return Err(format!(
                "the container option {name} is not on the list of options that jactionlint passes through (--unsafe-container-options allows any option)"
            ));
        };
        out.push(w.clone());
        if has_value && !has_eq {
            if i + 1 >= words.len() {
                return Err(format!("the container option {name} needs a value"));
            }
            i += 1;
            check_env_value(name, &words[i])?;
            out.push(words[i].clone());
        } else if has_eq {
            check_env_value(name, w.split_once('=').map_or("", |(_, v)| v))?;
        }
        i += 1;
    }
    Ok(out)
}

/// Refuses `--env NAME` and `-e NAME` without `=VALUE`: the engine then copies the variable from its own
/// environment, which is the environment of jactionlint (a token of the user, say), not the scrubbed one of the job.
/// Podman also takes a pattern such as `-e 'AWS_*'` there. v2 passes such an option through.
fn check_env_value(name: &str, value: &str) -> Result<(), String> {
    if (name == "--env" || name == "-e") && !value.contains('=') {
        return Err(format!(
            "the container option {name} {value} is refused: without =VALUE the container engine copies {value} from the environment of jactionlint; write {name} {value}=VALUE (--unsafe-container-options allows it){}",
            explain_ref("container-option-refused")
        ));
    }
    Ok(())
}

/// Whether the containers of a job are cut off from the network, because `--net` restricts the network of the steps
/// (v2 gives containers the network whatever `--net` says). The job network is then created `--internal`, so that
/// its containers reach each other and nothing else, and a Docker action outside a job container gets
/// `--network none`. The proxy of `--net=proxy` listens on the loopback of this machine, which containers cannot
/// reach, so in that mode they have no network either, and are told so with [`PROXY_NOTE`].
pub(crate) fn no_network(net: crate::sandbox::Net) -> bool {
    net != crate::sandbox::Net::Open
}

/// The note of a job or a Docker action whose containers have no network under `--net=proxy`.
pub(crate) const PROXY_NOTE: &str = "--net=proxy: containers have no network, they cannot reach the proxy";

/// The deadline of the container that gives the files root wrote in the mounts of a Docker action back to the user.
static CHOWN_TIMEOUT_MS: std::sync::atomic::AtomicU64 = std::sync::atomic::AtomicU64::new(10 * 60 * 1000);

/// How long the `chown` after a Docker action may take: it runs the action's image, whose `chown` could hang.
pub(crate) fn chown_timeout() -> Duration {
    Duration::from_millis(CHOWN_TIMEOUT_MS.load(std::sync::atomic::Ordering::Relaxed))
}

/// Changes the deadline of the `chown` after a Docker action, for tests.
#[doc(hidden)]
pub fn set_chown_timeout(d: Duration) {
    CHOWN_TIMEOUT_MS.store(d.as_millis() as u64, std::sync::atomic::Ordering::Relaxed);
}

/// The deadline of the `kill` that stops what a step left running in the job container after it timed out or was
/// cancelled.
static EXEC_KILL_TIMEOUT_MS: std::sync::atomic::AtomicU64 = std::sync::atomic::AtomicU64::new(60 * 1000);

/// How long the `kill` after a step that timed out or was cancelled in the job container may take. It is the image's
/// `kill`, which could hang; past the deadline the step ends, and the containers are still removed when the job is
/// done. v2 gives it no deadline.
pub(crate) fn exec_kill_timeout() -> Duration {
    Duration::from_millis(EXEC_KILL_TIMEOUT_MS.load(std::sync::atomic::Ordering::Relaxed))
}

/// Changes the deadline of the `kill` after a step in the job container, for tests.
#[doc(hidden)]
pub fn set_exec_kill_timeout(d: Duration) {
    EXEC_KILL_TIMEOUT_MS.store(d.as_millis() as u64, std::sync::atomic::Ordering::Relaxed);
}

/// `hardening`: the arguments every container of jactionlint gets: no capability beyond what a root userland needs,
/// no new privileges, no privileged mode, no host network, no Docker socket, only the mounts jactionlint adds.
pub fn hardening() -> Vec<String> {
    let mut args: Vec<String> = ["--cap-drop=ALL", "--security-opt", "no-new-privileges"].map(String::from).into();
    for c in ["CHOWN", "DAC_OVERRIDE", "FOWNER", "FSETID", "KILL", "SETGID", "SETUID", "SETPCAP", "NET_BIND_SERVICE"] {
        args.push("--cap-add".into());
        args.push(c.into());
    }
    args
}

/// `remapEnv`: rewrites the paths of this machine in an environment to the paths inside a container.
pub fn remap_env(env: &[String], mounts: &[(String, String)]) -> Vec<String> {
    env.iter()
        .map(|kv| {
            let Some((k, v)) = kv.split_once('=') else { return kv.clone() };
            let mut best: Option<usize> = None;
            for (j, m) in mounts.iter().enumerate() {
                if (v == m.0 || v.starts_with(&format!("{}/", m.0)))
                    && best.is_none_or(|b| m.0.len() > mounts[b].0.len())
                {
                    best = Some(j);
                }
            }
            match best {
                Some(b) => format!("{k}={}{}", mounts[b].1, v.strip_prefix(mounts[b].0.as_str()).unwrap_or(v)),
                None => format!("{k}={v}"),
            }
        })
        .collect()
}

/// Prefixes of the variables that the client of the engine, the libraries it loads or the programs it starts read on
/// this machine (compared in upper case). Prefixes that secrets commonly have (`SSH_`, `SSL_`) are not listed: a
/// private key in `SSH_PRIVATE_KEY` is the usual value with line breaks.
const CLIENT_ENV_PREFIXES: &[&str] = &[
    "LD_",
    "DYLD_",
    "DOCKER_",
    "CONTAINER", // CONTAINER_HOST, CONTAINERS_CONF, CONTAINERS_STORAGE_CONF, CONTAINERD_*
    "PODMAN_",
    "BUILDAH_",
    "BUILDKIT_",
    "XDG_",
    "OPENSSL_",
    "GNUTLS_",
    "MALLOC_",
    "GLIBC_",
    "GCONV_",
    "SYSTEMD_",
    "DBUS_",
    "OTEL_",
];

/// The same, whole names.
const CLIENT_ENV_NAMES: &[&str] = &[
    "HOME",
    "PATH",
    "TMPDIR",
    "TMP",
    "TEMP",
    "SHELL",
    "ENV",
    "BASH_ENV",
    "IFS",
    "GODEBUG",
    "GOTRACEBACK",
    "GOMAXPROCS",
    "GOGC",
    "GOMEMLIMIT",
    "GORACE",
    "GOFIPS140",
    "LOCPATH",
    "NLSPATH",
    "HOSTALIASES",
    "RES_OPTIONS",
    "LOCALDOMAIN",
    "TZ",
    "TZDIR",
    "NOTIFY_SOCKET",
    "LISTEN_FDS",
    "LISTEN_PID",
    "LISTEN_FDNAMES",
    "SSH_AUTH_SOCK",
    "SSH_ASKPASS_REQUIRE",
    "SSL_CERT_FILE",
    "SSL_CERT_DIR",
    "REGISTRY_AUTH_FILE",
    "STORAGE_DRIVER",
    "STORAGE_OPTS",
    "USERPROFILE",
    "APPDATA",
    "LOCALAPPDATA",
    "PROGRAMDATA",
    "SYSTEMROOT",
    "WINDIR",
    "COMSPEC",
    "PATHEXT",
];

/// Whether the client of the engine (docker or podman on this machine), the dynamic loader, the C library, the Go
/// runtime or a helper it starts reads the variable: what loads code (`LD_PRELOAD`, `DYLD_INSERT_LIBRARIES`,
/// `GCONV_PATH`, `OPENSSL_CONF`), what the client reads its configuration, credentials helpers, plugins and runtime
/// from (`DOCKER_CONFIG`, `CONTAINERS_CONF`, `HOME`, `XDG_CONFIG_HOME`, `PATH`), and which daemon, proxy or
/// certificates it talks to (`DOCKER_HOST`, `CONTAINER_HOST`, `HTTPS_PROXY`, `SSL_CERT_FILE`).
pub(crate) fn client_reads_env(name: &str) -> bool {
    let u = name.to_ascii_uppercase();
    crate::sandbox::is_dangerous_env(&u)
        || CLIENT_ENV_NAMES.contains(&u.as_str())
        || CLIENT_ENV_PREFIXES.iter().any(|p| u.starts_with(p))
        || u.ends_with("_PROXY")
}

/// `envArgs`: passes an environment to docker run or exec without putting values in the process list: single-line
/// values go in an env file, values with line breaks (which env files cannot hold) are named with -e and travel in the
/// environment of the client. It returns the arguments and the extra environment for the client.
///
/// The client runs on this machine, outside the container, so a value with a line break is refused for a name that
/// the client reads itself ([`client_reads_env`]): `LD_PRELOAD="/tmp/x.so:\n"` on a step would make the client load
/// a library that the workflow wrote, outside the container. v2 passes every name.
///
/// `dir` is [`crate::rundir::RunDir::client`] of the job, which no container mounts and no step can write: a line
/// with no `=` that a step added to the file between its write and the client's read would have the client copy that
/// variable of this machine (`GITHUB_TOKEN`, say) into the container. v2 writes the file in the directory of the step
/// files, which a job container mounts writable.
pub fn env_args(dir: &str, name: &str, env: &[String]) -> Result<(Vec<String>, Vec<String>), String> {
    let mut args = Vec::new();
    let mut client_env = Vec::new();
    let mut b = String::new();
    for kv in env {
        let k = match kv.split_once('=') {
            Some((k, _)) if !k.is_empty() => k,
            _ => continue,
        };
        if kv.contains(['\n', '\r']) {
            if client_reads_env(k) {
                return Err(format!(
                    "the value of {k} has a line break, which only the environment of the container engine's client \
                     can carry into a container, and the client on this machine reads {k} itself: it is not passed"
                ));
            }
            args.push("-e".to_string());
            args.push(k.to_string());
            client_env.push(kv.clone());
            continue;
        }
        b.push_str(kv);
        b.push('\n');
    }
    if !b.is_empty() {
        if dir.is_empty() {
            return Err("there is no directory for the env file of the container engine's client".to_string());
        }
        let p = join2(dir, name);
        // made anew, never through whatever is at the path
        crate::util::write_new_file(&p, b.as_bytes(), 0o600)?;
        args.splice(0..0, ["--env-file".to_string(), p]);
    }
    Ok((args, client_env))
}

/// `os.Environ()`.
pub(crate) fn environ() -> Vec<String> {
    std::env::vars_os().map(|(k, v)| format!("{}={}", k.to_string_lossy(), v.to_string_lossy())).collect()
}

/// `os.Getuid()` and `os.Getgid()`; -1 where there are none, as in Go.
pub(crate) fn uid_gid() -> (i64, i64) {
    #[cfg(unix)]
    {
        // SAFETY: getuid and getgid cannot fail
        unsafe { (i64::from(libc::getuid()), i64::from(libc::getgid())) }
    }
    #[cfg(not(unix))]
    {
        (-1, -1)
    }
}
