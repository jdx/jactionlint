//! The job container and its services (jobcontainer.go).

use std::collections::BTreeMap;
use std::sync::Arc;
use std::sync::atomic::{AtomicU64, Ordering};
use std::time::{Duration, Instant, SystemTime, UNIX_EPOCH};

use jactionlint_expr::eval::Value;
use jactionlint_workflow::ast::Container;

use super::{
    CtrEngine, PROXY_NOTE, check_image_trust, env_args, environ, hardening, no_network, parse_options, uid_gid,
};
use crate::ctx::Context;
use crate::engine::sanitize_name;
use crate::explain::explain_ref;
use crate::job::JobRun;
use crate::platform::{Platform, option_platform, parse_platform};
use crate::sandbox::{Net, POLICY_VERSION, Policy};
use crate::util::{join2, mkdir_all, write_file, write_new_file};

/// `jobContainer`: the container a job runs its steps in (container: of the job, or --container) with the services
/// next to it. The container is its own boundary: steps inside it get the hardening of the container, not the
/// Landlock sandbox of the host.
#[derive(Debug)]
pub struct JobContainer {
    pub eng: Arc<CtrEngine>,
    pub name: String,
    pub network: String,
    pub image: String,
    pub image_env: Vec<String>,
    pub services: Vec<ServiceContainer>,
    /// --container: a root userland with a sudo that runs the command.
    pub root: bool,
    /// False for a job that runs on this machine and only has services next to it.
    pub in_container: bool,
    /// Where the env files of `exec` go: [`crate::rundir::RunDir::client`] of the job, which the container does not
    /// mount.
    pub env_dir: String,
    pub mounts: Vec<(String, String)>,
}

/// `serviceContainer`.
#[derive(Debug, Clone)]
pub struct ServiceContainer {
    pub id: String,
    pub name: String,
    pub image: String,
    /// Container port -> port on this machine.
    pub ports: BTreeMap<String, String>,
}

/// Stops the job container when it is dropped (`defer jc.stop(context.WithoutCancel(ctx))`).
pub(crate) struct StopGuard(pub(crate) Arc<JobContainer>);

impl Drop for StopGuard {
    fn drop(&mut self) {
        self.0.stop(&Context::background());
    }
}

/// How long [`JobContainer::stop`] waits for each engine command: the `chown` of the mounted directories, the
/// removal of each container and that of the network.
const STOP_TIMEOUT: Duration = Duration::from_secs(60);

/// `hostPortFlag`.
const HOST_PORT_FLAG: &str = "127.0.0.1:";

/// The sudo of --container: the job is root in its own container, so sudo only runs the command.
const SUDO_SHIM: &str = "#!/bin/sh\nwhile [ $# -gt 0 ]; do case \"$1\" in -n|-E|-S|-H|-k|-A|--non-interactive|--preserve-env) shift ;; -u) shift 2 ;; --) shift; break ;; -*) shift ;; *) break ;; esac; done\nexec \"$@\"\n";

impl JobRun {
    /// `ctrSay`.
    fn ctr_say(&self) -> impl Fn(&str) + '_ {
        move |s: &str| self.pr.note(1, s)
    }

    /// `startContainer`: creates the network, the services and the job container.
    pub(crate) fn start_container(
        &mut self,
        ctx: &Context,
        image: &str,
        spec: Option<&Container>,
        root_mode: bool,
    ) -> Result<JobContainer, String> {
        let e = self.e.clone();
        let cfg = e.cfg.clone();
        let eng = e.container_engine(ctx)?;
        let seq = e.next_container_seq();
        let prefix = format!("jactionlint-{}-{seq}", std::process::id());
        let mut jc = JobContainer {
            eng: eng.clone(),
            name: format!("{prefix}-job"),
            network: format!("{prefix}-net"),
            image: image.to_string(),
            image_env: Vec::new(),
            services: Vec::new(),
            root: root_mode,
            in_container: !image.is_empty(),
            env_dir: self.rd.client.clone(),
            mounts: Vec::new(),
        };

        if !image.is_empty() {
            check_image_trust(image, cfg.trust_images || cfg.trust_actions)?;
        }
        // The container's options are read first: with --unsafe-container-options they can name a --platform. They
        // are read again once the runner context has the container's platform, for the docker run line.
        let read_options = |jr: &JobRun| -> Result<Vec<String>, String> {
            let Some(o) = spec.and_then(|s| s.options.as_ref()).filter(|_| !image.is_empty()) else {
                return Ok(Vec::new());
            };
            let o = jr.interp(&jr.env, &o.value)?;
            parse_options(&o, cfg.unsafe_container_options)
        };
        let mut opts = read_options(self)?;
        // runPlatform is given to docker run after the options, so the container runs on the platform its Node.js
        // and runner context were chosen for, even when an option's --platform was not recognized.
        let mut run_platform = String::new();
        if !image.is_empty() {
            let mut want = cfg.platform.clone();
            let p = option_platform(&opts);
            if !p.is_empty() {
                want = p;
            }
            eng.pull(ctx, image, &want, &self.ctr_say())?;
            jc.image_env = eng.image_env(ctx, image);
            // The steps run on the platform of the container, not of this machine: the Node.js of JavaScript
            // actions and runner.os/runner.arch follow it.
            // docker run takes DOCKER_DEFAULT_PLATFORM when there is no --platform; image inspect does not
            if want.is_empty() && eng.kind == "docker" {
                want = std::env::var("DOCKER_DEFAULT_PLATFORM").unwrap_or_default();
            }
            let plat: Result<Platform, String> =
                if !want.is_empty() { parse_platform(&want) } else { eng.image_platform(ctx, image) };
            let plat = plat.map_err(|err| format!("cannot tell the platform of {image}: {err}"))?;
            self.use_platform(plat)?;
            run_platform = want;
            opts = read_options(self)?;
        }
        let mut create = vec!["network", "create", "--label", "jactionlint=1"];
        if no_network(cfg.net) {
            create.push("--internal");
            if cfg.net == Net::Proxy {
                self.ctr_say()(PROXY_NOTE);
            }
        }
        create.push(&jc.network);
        eng.output(ctx, &create)?;
        // From here on every error stops what was started: the network, the services and the job container.
        match self.start_in_network(ctx, &mut jc, &prefix, spec, root_mode, opts, run_platform) {
            Ok(()) => Ok(jc),
            Err(err) => {
                jc.stop(&Context::background());
                Err(err)
            }
        }
    }

    /// The part of `startContainer` after the network is created: the services and the job container. They are
    /// registered in `jc` before they are started, so that [`JobContainer::stop`] removes them whatever fails.
    #[allow(clippy::too_many_arguments)]
    fn start_in_network(
        &self,
        ctx: &Context,
        jc: &mut JobContainer,
        prefix: &str,
        spec: Option<&Container>,
        root_mode: bool,
        opts: Vec<String>,
        run_platform: String,
    ) -> Result<(), String> {
        let eng = jc.eng.clone();
        let image = jc.image.clone();
        let image = image.as_str();

        // services
        let pj = self.pj.clone();
        if let Some(svcs) = pj.job.services.as_ref().and_then(|s| s.value.as_ref()) {
            let mut ids: Vec<&String> = svcs.keys().collect();
            ids.sort();
            for id in ids {
                let svc = &svcs[id];
                self.start_service(ctx, jc, id, Some(&svc.container), prefix)
                    .map_err(|err| format!("service {id}: {err}"))?;
            }
        }

        if image.is_empty() {
            return Ok(());
        }
        // the job container: the directories of the job are mounted at the same path as on this machine
        let mut mounts: Vec<(String, String)> = Vec::new();
        let mut vol = |host: &str, ro: bool| -> Vec<String> {
            let mut m = format!("{host}:{host}");
            if ro {
                m.push_str(":ro");
            }
            mounts.push((host.to_string(), host.to_string()));
            vec!["-v".to_string(), m]
        };
        let mut args: Vec<String> =
            ["run", "-d", "--init", "--name", &jc.name, "--network", &jc.network, "--label", "jactionlint=1"]
                .map(String::from)
                .into();
        args.extend(hardening());
        args.extend(vol(&self.work, false));
        args.extend(vol(&self.rd.home, false));
        args.extend(vol(&self.rd.temp, false));
        args.extend(vol(&self.rd.files, false));
        args.extend(vol(&self.rd.tool_cache, false));
        let dirs = self.action_dirs();
        if let Some(d) = dirs.first()
            && mkdir_all(d).is_ok()
        {
            args.extend(vol(d, true));
        }
        if root_mode {
            // sudo works as it does on a hosted runner, because the job is root in its own container
            let shim = join2(&self.rd.root, "sudo");
            if write_file(&shim, SUDO_SHIM.as_bytes(), 0o755).is_ok() {
                args.extend(["-v".to_string(), format!("{shim}:/usr/local/bin/sudo:ro")]);
            }
        }
        if let Some(spec) = spec {
            // the container's own env and options
            let mut envs = Vec::new();
            if spec.env.is_some() {
                let mut m = BTreeMap::new();
                self.add_env(&mut m, spec.env.as_ref(), &self.env)?;
                envs.extend(m.into_iter().map(|(k, v)| format!("{k}={v}")));
            }
            let (ea, cenv) = env_args(&self.rd.client, "container.env", &envs)?;
            if !cenv.is_empty() {
                return Err("container env values with line breaks are not supported".to_string());
            }
            args.extend(ea);
            args.extend(opts);
            for p in spec.ports.iter().flatten() {
                args.extend(["-p".to_string(), format!("127.0.0.1:{}", p.value)]);
            }
        }
        if !run_platform.is_empty() {
            args.extend(["--platform".to_string(), run_platform]);
        }
        args.extend(["-w", &self.work, "--entrypoint", "tail", image, "-f", "/dev/null"].map(String::from));
        eng.output_v(ctx, &args)?;
        jc.mounts = mounts;
        // A remote engine, or one in another mount namespace, cannot see the directories that were just mounted;
        // say so now instead of failing in the first step with "no such file".
        let marker = join2(&self.rd.temp, ".jactionlint-mount-check");
        if write_new_file(&marker, b"x", 0o644).is_ok()
            && eng.output(ctx, &["exec", &jc.name, "test", "-f", &marker]).is_err()
        {
            return Err(format!(
                "the container cannot see the directories of this run ({}): the engine runs on another machine or in another file system namespace, so jactionlint cannot mount the workspace into it{}",
                self.rd.root,
                explain_ref("container-mount-invisible")
            ));
        }
        Ok(())
    }

    /// `startService`: starts one entry of services: and waits until it is healthy when it has a health check.
    fn start_service(
        &self,
        ctx: &Context,
        jc: &mut JobContainer,
        id: &str,
        spec: Option<&Container>,
        prefix: &str,
    ) -> Result<(), String> {
        let cfg = self.e.cfg.clone();
        let Some((spec, img)) = spec.and_then(|s| s.image.as_ref().map(|i| (s, i))) else {
            return Err("it has no image".to_string());
        };
        let image = self.interp(&self.env, &img.value)?;
        check_image_trust(&image, cfg.trust_images || cfg.trust_actions)?;
        jc.eng.pull(ctx, &image, &cfg.platform, &self.ctr_say())?;
        let sc = ServiceContainer {
            id: id.to_string(),
            name: format!("{prefix}-svc-{}", sanitize_name(id)),
            image: image.clone(),
            ports: BTreeMap::new(),
        };
        let mut args: Vec<String> = [
            "run",
            "-d",
            "--init",
            "--name",
            &sc.name,
            "--network",
            &jc.network,
            "--network-alias",
            id,
            "--label",
            "jactionlint=1",
        ]
        .map(String::from)
        .into();
        if !cfg.platform.is_empty() {
            args.extend(["--platform".to_string(), cfg.platform.clone()]);
        }
        args.extend(hardening());
        let mut envs = Vec::new();
        if spec.env.is_some() {
            let mut m = BTreeMap::new();
            self.add_env(&mut m, spec.env.as_ref(), &self.env)?;
            envs.extend(m.into_iter().map(|(k, v)| format!("{k}={v}")));
        }
        let (ea, cenv) = env_args(&self.rd.client, &format!("service-{}.env", sanitize_name(id)), &envs)?;
        if !cenv.is_empty() {
            return Err("env values with line breaks are not supported".to_string());
        }
        args.extend(ea);
        for p in spec.ports.iter().flatten() {
            let pv = self.interp(&self.env, &p.value)?;
            if pv.contains(':') {
                args.extend(["-p".to_string(), format!("{HOST_PORT_FLAG}{pv}")]);
            } else {
                args.extend(["-p".to_string(), format!("{HOST_PORT_FLAG}:{pv}")]);
            }
        }
        if let Some(o) = &spec.options {
            let o = self.interp(&self.env, &o.value)?;
            args.extend(parse_options(&o, cfg.unsafe_container_options)?);
        }
        if let Some(ep) = &spec.entrypoint {
            args.extend(["--entrypoint".to_string(), ep.value.clone()]);
        }
        args.push(image);
        if let Some(c) = &spec.command {
            args.extend(crate::util::fields(&c.value).into_iter().map(str::to_string));
        }
        // registered before it is started: jc.stop removes it when it fails to start or to become healthy
        let name = sc.name.clone();
        jc.services.push(sc);
        jc.eng.output_v(ctx, &args)?;
        // the ports on this machine
        let out = jc.eng.output(ctx, &["inspect", "--format", "{{json .NetworkSettings.Ports}}", &name]);
        let ports = parse_ports(&out.unwrap_or_default());
        if let Some(sc) = jc.services.last_mut() {
            sc.ports.extend(ports);
        }
        // wait for the health check, if the image or the options define one
        let has = jc.eng.output(ctx, &["inspect", "--format", "{{if .State.Health}}yes{{end}}", &name]);
        if has.unwrap_or_default().trim() == "yes" {
            let deadline = Instant::now() + Duration::from_secs(5 * 60);
            loop {
                let st = jc.eng.output(ctx, &["inspect", "--format", "{{.State.Health.Status}}", &name]);
                match st.unwrap_or_default().trim() {
                    "healthy" => return Ok(()),
                    "unhealthy" => return Err("the container became unhealthy".to_string()),
                    _ => {}
                }
                if Instant::now() > deadline || ctx.is_done() {
                    return Err("it was not healthy after 5 minutes".to_string());
                }
                std::thread::sleep(Duration::from_secs(1));
            }
        }
        Ok(())
    }
}

/// `parsePorts`: reads `{"5432/tcp":[{"HostIp":"127.0.0.1","HostPort":"49153"}]}`.
pub fn parse_ports(js: &str) -> BTreeMap<String, String> {
    let mut out = BTreeMap::new();
    let Ok(serde_json::Value::Object(m)) = serde_json::from_str::<serde_json::Value>(js.trim()) else {
        return out;
    };
    for (k, v) in &m {
        let first = match v {
            serde_json::Value::Null => continue,
            serde_json::Value::Array(a) if a.is_empty() => continue,
            serde_json::Value::Array(a) => &a[0],
            _ => return BTreeMap::new(),
        };
        // encoding/json matches the field names without regard to case
        let host_port = match first {
            serde_json::Value::Object(o) => {
                match o.iter().rfind(|(f, _)| f.eq_ignore_ascii_case("HostPort")).map(|(_, v)| v) {
                    None | Some(serde_json::Value::Null) => String::new(),
                    Some(serde_json::Value::String(s)) => s.clone(),
                    Some(_) => return BTreeMap::new(),
                }
            }
            serde_json::Value::Null => String::new(),
            _ => return BTreeMap::new(),
        };
        let k = k.strip_suffix("/tcp").unwrap_or(k);
        let k = k.strip_suffix("/udp").unwrap_or(k);
        out.insert(k.to_string(), host_port);
    }
    out
}

impl JobContainer {
    /// `stop`: removes the containers and the network, and gives the files back to the user first.
    pub fn stop(&self, ctx: &Context) {
        self.stop_within(ctx, STOP_TIMEOUT);
    }

    /// [`stop`](Self::stop) with `limit` for each engine command. Every command has a deadline of its own, so that a
    /// `chown` that hangs or takes long on a large workspace, or a removal that does, cannot leave the containers
    /// after it running. v2 shares one minute between them all.
    pub(crate) fn stop_within(&self, ctx: &Context, limit: Duration) {
        let run = |args: &[&str]| {
            let c = ctx.with_timeout(limit);
            let _ = self.eng.output(&c, args);
            c.cancel();
        };
        // files made by root in the mounted directories would otherwise stay owned by root
        if self.in_container {
            let (uid, gid) = uid_gid();
            let dirs: Vec<&str> = self.mounts.iter().map(|m| m.0.as_str()).collect();
            if !dirs.is_empty() && uid != 0 {
                let uidgid = format!("{uid}:{gid}");
                let mut args = vec!["exec", &self.name, "chown", "-R", &uidgid];
                args.extend(dirs);
                run(&args);
            }
        }
        for s in &self.services {
            run(&["rm", "-f", "-v", &s.name]);
        }
        if self.in_container {
            run(&["rm", "-f", "-v", &self.name]);
        }
        run(&["network", "rm", &self.network]);
    }

    /// `jobContext`: the job.container and job.services contexts.
    pub fn job_context(&self, status: &str) -> Value {
        let mut svcs = BTreeMap::new();
        for s in &self.services {
            let ports: BTreeMap<String, Value> =
                s.ports.iter().map(|(c, h)| (c.clone(), Value::String(h.clone()))).collect();
            svcs.insert(
                s.id.clone(),
                Value::object_from([
                    ("id", Value::String(s.name.clone())),
                    ("network", Value::String(self.network.clone())),
                    ("ports", Value::object(ports)),
                ]),
            );
        }
        Value::object_from([
            ("status", Value::String(status.to_string())),
            (
                "container",
                Value::object_from([
                    ("id", Value::String(self.name.clone())),
                    ("network", Value::String(self.network.clone())),
                ]),
            ),
            ("services", Value::object(svcs)),
        ])
    }

    /// `execPolicy`: turns the policy of a step into the engine command that runs it in the job container.
    /// The env file of each call has a name of its own: the steps of a job can run at the same time (`parallel`, a
    /// background step), and two calls within one tick of the clock would otherwise share one, so that a step could
    /// start with the environment of the other or without its file. v2 names it from the clock only.
    pub fn exec_policy(&self, pol: &Policy, dir: &str) -> Result<Policy, String> {
        static SEQ: AtomicU64 = AtomicU64::new(0);
        let nanos = SystemTime::now().duration_since(UNIX_EPOCH).map_or(0, |d| d.as_nanos());
        let seq = SEQ.fetch_add(1, Ordering::Relaxed);
        let name = format!("exec-{}-{}.env", base36(nanos), base36(u128::from(seq)));
        let (env_list, client_env) = env_args(&self.env_dir, &name, &pol.env)?;
        let mut argv: Vec<String> = [self.eng.bin.as_str(), "exec", "-i", "-w", dir].map(String::from).into();
        argv.extend(env_list);
        argv.push(self.name.clone());
        argv.extend(pol.argv.iter().cloned());
        let mut env = environ();
        env.extend(client_env);
        Ok(Policy { version: POLICY_VERSION, net: Net::Open, argv, env, dir: String::new(), ..Policy::default() })
    }
}

/// `strconv.FormatInt(n, 36)`.
fn base36(mut n: u128) -> String {
    const DIGITS: &[u8] = b"0123456789abcdefghijklmnopqrstuvwxyz";
    if n == 0 {
        return "0".to_string();
    }
    let mut b = Vec::new();
    while n > 0 {
        b.push(DIGITS[(n % 36) as usize]);
        n /= 36;
    }
    b.reverse();
    String::from_utf8(b).unwrap_or_default()
}
