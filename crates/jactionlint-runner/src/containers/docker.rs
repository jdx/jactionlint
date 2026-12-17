//! Docker actions (dockeraction.go).

use std::collections::BTreeMap;
use std::time::Duration;

use jactionlint_expr::eval::{Env, Value};
use jactionlint_workflow::ast::Step;
use sha2::{Digest, Sha256};

use super::{
    PROXY_NOTE, check_image_trust, chown_timeout, env_args, environ, hardening, no_network, remap_env, uid_gid,
};
use crate::action::{ActionMeta, ResolvedAction, input_env};
use crate::ctx::Context;
use crate::job::{JobRun, StepResult};
use crate::printer::Label;
use crate::sandbox::{Net, POLICY_VERSION, Policy};
use crate::step::{Effects, Emit};
use crate::util::{in_dir, join2};

// The paths that a Docker action sees, as on a hosted runner.
const CTR_WORKSPACE: &str = "/github/workspace";
const CTR_HOME: &str = "/github/home";
const CTR_TEMP: &str = "/github/runner_temp";
const CTR_FILES: &str = "/github/file_commands";
const CTR_EVENT: &str = "/github/workflow/event.json";
const CTR_TOOLS: &str = "/opt/hostedtoolcache";

impl JobRun {
    /// `runDockerAction`: runs `runs.using: docker` and `uses: docker://image`. The skip reason is set (and nothing
    /// ran) when the engine is not available.
    #[allow(clippy::too_many_arguments)]
    pub(crate) fn run_docker_action(
        &mut self,
        n: &Label,
        step: &Step,
        ra: &ResolvedAction,
        meta: &ActionMeta,
        inputs: &BTreeMap<String, String>,
        _id: &str,
        ev: &Env,
        emit: &Emit,
        say: &dyn Fn(&str),
        ctx: &Context,
    ) -> (StepResult, Option<Effects>, String) {
        let e = self.e.clone();
        let cfg = e.cfg.clone();
        let failf = |msg: String| {
            emit(&format!("error: {msg}"));
            (StepResult::of("failure", msg), Some(Effects::default()), String::new())
        };
        if cfg.no_containers {
            return (StepResult::default(), None, "it is a Docker action and --no-containers is set".to_string());
        }
        let eng = match e.container_engine(ctx) {
            Ok(eng) => eng,
            Err(err) => return (StepResult::default(), None, format!("it is a Docker action: {err}")),
        };

        // the image: a registry image, or a Dockerfile built here
        let image;
        if let Some(img) = meta.image.strip_prefix("docker://") {
            image = img.to_string();
            if let Err(err) = check_image_trust(&image, cfg.trust_images || cfg.trust_actions) {
                return failf(err);
            }
            if let Err(err) = eng.pull(ctx, &image, &cfg.platform, say) {
                return failf(err);
            }
        } else if !meta.image.is_empty() {
            let dockerfile = join2(&ra.dir, &meta.image);
            if !in_dir(&ra.dir, &dockerfile) {
                return failf(format!("the Dockerfile {} is outside the action", meta.image));
            }
            if ra.local
                && let Err(err) = open_local_dockerfile(&self.work, &dockerfile)
            {
                return failf(err);
            }
            let sum = Sha256::digest(format!("{dockerfile}|{}|{}", ra.sha, cfg.platform).as_bytes());
            image = format!("jactionlint-action:{}", sum[..8].iter().map(|b| format!("{b:02x}")).collect::<String>());
            say(&format!("building the image of {}", ra.spec));
            let mut args: Vec<&str> = vec!["build", "-q", "-t", &image, "-f", &dockerfile];
            if !cfg.platform.is_empty() {
                args.extend(["--platform", &cfg.platform]);
            }
            args.push(&ra.dir);
            if let Err(err) = eng.output(ctx, &args) {
                return failf(err);
            }
        } else {
            return failf("the action has no runs.image".to_string());
        }

        let pr = match self.prepare_env(n, step, ev, &self.action_env()) {
            Ok(p) => p,
            Err(err) => return failf(err),
        };
        // inputs and the env of action.yml
        let mut aenv = input_env(inputs);
        let menv = meta.env.clone().unwrap_or_default();
        let ienv = if !menv.is_empty() || !meta.args.is_empty() {
            // Go copies the contexts and the status functions only
            let mut c = Env { contexts: ev.contexts.clone(), status: ev.status.clone(), hash_files: None };
            let inp: BTreeMap<String, Value> =
                inputs.iter().map(|(k, v)| (k.clone(), Value::String(v.clone()))).collect();
            c.contexts.insert("inputs".into(), Value::object(inp));
            c
        } else {
            ev.clone()
        };
        for (k, v) in &menv {
            match ienv.interpolate(v) {
                Ok(s) => {
                    aenv.insert(k.clone(), s);
                }
                Err(err) => return failf(err.to_string()),
            }
        }
        let mut args = Vec::new();
        for a in &meta.args {
            match ienv.interpolate(a) {
                Ok(s) => args.push(s),
                Err(err) => return failf(err.to_string()),
            }
        }

        // paths of this machine become the paths of a hosted runner inside the container
        let files_dir = pr.files.dir.clone();
        let rd = self.rd.clone();
        let mounts: Vec<(String, String)> = [
            (&pr.files.event, CTR_EVENT),
            (&files_dir, CTR_FILES),
            (&self.work, CTR_WORKSPACE),
            (&rd.home, CTR_HOME),
            (&rd.temp, CTR_TEMP),
            (&rd.tool_cache, CTR_TOOLS),
        ]
        .into_iter()
        .map(|(h, c)| (h.clone(), c.to_string()))
        .collect();
        let env = remap_env(&pr.env, &mounts);
        // the image has its own PATH
        let mut kept: Vec<String> = env.into_iter().filter(|kv| !kv.starts_with("PATH=")).collect();
        kept.extend(aenv.iter().map(|(k, v)| format!("{k}={v}")));
        let (ea, cenv) = match env_args(&rd.files, &format!("docker-action-{}.env", n.0.replace(' ', "-")), &kept) {
            Ok(x) => x,
            Err(err) => return failf(err),
        };

        // The container has a name of its own, by which it is removed after the step: a timeout or a cancellation
        // stops the engine's client only, and a container that ignores SIGTERM would run on. It is created first, by
        // a client that neither of them stops, and then started with `start -a` as the step: a `docker run` stopped
        // before the engine had created its container left one that the removal had not found.
        let name = format!("jactionlint-{}-{}-action", std::process::id(), e.next_container_seq());
        let mut create: Vec<String> =
            ["create", "--rm", "--init", "--label", "jactionlint=1", "--workdir", CTR_WORKSPACE, "--name", &name]
                .map(String::from)
                .into();
        if let Some(c) = &self.ctr {
            create.extend(["--network".to_string(), c.network.clone()]);
        } else if no_network(cfg.net) {
            create.extend(["--network".to_string(), "none".to_string()]);
            if cfg.net == Net::Proxy {
                say(PROXY_NOTE);
            }
        }
        if !cfg.platform.is_empty() {
            create.extend(["--platform".to_string(), cfg.platform.clone()]);
        }
        create.extend(hardening());
        create.extend([
            "-v".to_string(),
            format!("{}:{CTR_WORKSPACE}", self.work),
            "-v".to_string(),
            format!("{}:{CTR_HOME}", rd.home),
            "-v".to_string(),
            format!("{}:{CTR_TEMP}", rd.temp),
            "-v".to_string(),
            format!("{files_dir}:{CTR_FILES}"),
            "-v".to_string(),
            format!("{}:{CTR_EVENT}:ro", pr.files.event),
            "-v".to_string(),
            format!("{}:{CTR_TOOLS}", rd.tool_cache),
        ]);
        create.extend(ea);
        if !meta.entrypoint.is_empty() {
            match ienv.interpolate(&meta.entrypoint) {
                Ok(ep) => create.extend(["--entrypoint".to_string(), ep]),
                Err(err) => return failf(err.to_string()),
            }
        }
        create.push(image.clone());
        create.extend(args);

        let remove = || {
            let _ =
                eng.output(&Context::background().with_timeout(Duration::from_secs(60)), &["rm", "-f", "-v", &name]);
        };
        if let Err(err) = eng.output_env(&Context::background().with_timeout(Duration::from_secs(60)), &create, &cenv) {
            // a create that timed out may still have made the container
            remove();
            return failf(err);
        }
        let argv = vec![eng.bin.clone(), "start".to_string(), "-a".to_string(), name.clone()];
        let direct = Policy { version: POLICY_VERSION, net: Net::Open, argv, env: environ(), ..Policy::default() };
        let work = self.work.clone();
        let (res, eff2) =
            self.launch_policy(n, Some(step), &pr, direct.argv.clone(), &work, &[], Some(&direct), emit.clone(), ctx);
        // as JobContainer::stop removes the job container; after a run that ended by itself, `--rm` has removed it
        remove();
        // Files that root wrote in the mounted directories go back to the user. The `chown` is the image's, so it
        // gets no network (it needs none), the hardening of the action, a name, and a deadline after which the
        // container is removed by that name. v2 runs it with the network and no deadline.
        let (uid, gid) = uid_gid();
        if uid != 0 {
            let owner = format!("{uid}:{gid}");
            let cname = format!("jactionlint-{}-{}-chown", std::process::id(), e.next_container_seq());
            let mut args: Vec<String> =
                ["run", "--rm", "--label", "jactionlint=1", "--name", &cname, "--network", "none"]
                    .map(String::from)
                    .into();
            if !cfg.platform.is_empty() {
                args.extend(["--platform".to_string(), cfg.platform.clone()]);
            }
            args.extend(hardening());
            args.extend([
                "--entrypoint".to_string(),
                "chown".to_string(),
                "-v".to_string(),
                format!("{work}:{CTR_WORKSPACE}"),
                "-v".to_string(),
                format!("{}:{CTR_HOME}", rd.home),
                "-v".to_string(),
                format!("{}:{CTR_TEMP}", rd.temp),
                "-v".to_string(),
                format!("{files_dir}:{CTR_FILES}"),
                image.clone(),
                "-R".to_string(),
                owner,
            ]);
            args.extend([CTR_WORKSPACE, CTR_HOME, CTR_TEMP, CTR_FILES].map(String::from));
            let _ = eng.output_v(&Context::background().with_timeout(chown_timeout()), &args);
            let _ =
                eng.output(&Context::background().with_timeout(Duration::from_secs(60)), &["rm", "-f", "-v", &cname]);
        }
        (res, Some(eff2), String::new())
    }
}

/// Opens the Dockerfile of a local action, which the engine's client reads as the user, outside the sandbox. It is
/// opened from the workspace one name at a time ([`crate::util::open_file_beneath`]): a link on its way that leads
/// out of the workspace, which a step may have made, is refused, and so is anything but a regular file, such as a
/// named pipe that the client would wait on before the step and its timeout start. Any failure fails the step before
/// the build. v2 passes the path to the engine whatever is there.
fn open_local_dockerfile(work: &str, dockerfile: &str) -> Result<std::fs::File, String> {
    let outside = || format!("the Dockerfile {dockerfile} resolves outside the workspace (a symlink?)");
    let r = crate::util::rel(work, dockerfile).ok_or_else(outside)?;
    crate::util::open_file_beneath(work, &r).map_err(|e| {
        if crate::util::leads_outside(&e) { outside() } else { crate::util::path_error("open", dockerfile, &e) }
    })
}

#[cfg(all(test, unix))]
mod tests {
    /// A named pipe that a step put in the place of the Dockerfile of a local action fails the check, without
    /// blocking on it, and so does a missing file; a link that stays in the workspace is followed.
    #[test]
    fn local_dockerfile_must_be_a_regular_file() {
        let t = crate::fetch::tests::TempDir::new();
        let act = t.0.join("act");
        std::fs::create_dir_all(&act).unwrap();
        let work = t.0.to_str().unwrap().to_string();
        let df = act.join("Dockerfile").to_str().unwrap().to_string();
        let fifo = std::ffi::CString::new(df.clone()).unwrap();
        // SAFETY: a valid C string
        assert_eq!(unsafe { libc::mkfifo(fifo.as_ptr(), 0o600) }, 0);
        let (tx, rx) = std::sync::mpsc::channel();
        let (w, d) = (work.clone(), df.clone());
        std::thread::spawn(move || tx.send(super::open_local_dockerfile(&w, &d).map(drop)));
        let err = rx.recv_timeout(std::time::Duration::from_secs(10)).expect("the check blocked on a named pipe");
        assert!(err.as_ref().is_err_and(|e| e.contains("not a regular file")), "{err:?}");
        std::fs::remove_file(&df).unwrap();
        assert!(super::open_local_dockerfile(&work, &df).is_err(), "a missing Dockerfile passed the check");
        std::fs::write(act.join("Dockerfile.real"), "FROM scratch\n").unwrap();
        std::os::unix::fs::symlink("Dockerfile.real", &df).unwrap();
        super::open_local_dockerfile(&work, &df).unwrap();
        std::fs::remove_file(&df).unwrap();
        std::os::unix::fs::symlink("/etc/passwd", &df).unwrap();
        let err = super::open_local_dockerfile(&work, &df).unwrap_err();
        assert!(err.contains("resolves outside the workspace"), "{err}");
    }
}
