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
            let (build_file, build_dir, stage) = match build_inputs(&self.rd.root, &self.work, ra, &dockerfile) {
                Ok(x) => x,
                Err(err) => return failf(err),
            };
            let sum = Sha256::digest(format!("{dockerfile}|{}|{}", ra.sha, cfg.platform).as_bytes());
            image = format!("jactionlint-action:{}", sum[..8].iter().map(|b| format!("{b:02x}")).collect::<String>());
            say(&format!("building the image of {}", ra.spec));
            let mut args: Vec<&str> = vec!["build", "-q", "-t", &image, "-f", &build_file];
            if !cfg.platform.is_empty() {
                args.extend(["--platform", &cfg.platform]);
            }
            args.push(&build_dir);
            let built = eng.output(ctx, &args);
            if let Some(s) = &stage {
                let _ = crate::util::remove_tree(s);
            }
            if let Err(err) = built {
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
        let (ea, cenv) = match env_args(&rd.client, &format!("docker-action-{}.env", n.0.replace(' ', "-")), &kept) {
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

/// The Dockerfile and the directory that `docker build` is given for the action `ra`, whose Dockerfile is
/// `dockerfile`, and the directory of copies to remove after the build. The engine's client reads them as the user,
/// outside the sandbox: those of a local action, which a step can change while the job runs, are checked
/// ([`open_local_dockerfile`]) and copied under `into` ([`stage_local_build`]); a downloaded action, which no step
/// can write, is built where it is.
fn build_inputs(
    into: &str,
    work: &str,
    ra: &ResolvedAction,
    dockerfile: &str,
) -> Result<(String, String, Option<String>), String> {
    if !ra.local {
        return Ok((dockerfile.to_string(), ra.dir.clone(), None));
    }
    let f = open_local_dockerfile(work, dockerfile)?;
    let in_action = crate::util::rel(&ra.dir, dockerfile)
        .filter(|r| !crate::util::leaves_dir(r))
        .ok_or_else(|| format!("the Dockerfile {dockerfile} is outside the action"))?;
    Ok(match stage_local_build(into, work, &ra.dir, &in_action, f)? {
        Some(s) => {
            (crate::util::join(&[&s, "dockerfile", &crate::util::base(dockerfile)]), join2(&s, "context"), Some(s))
        }
        None => (dockerfile.to_string(), ra.dir.clone(), None),
    })
}

/// Copies what the build of a local action reads into a new directory under `into`, a directory of the runner that
/// no step can write: `dockerfile/<name>`, the contents of `dockerfile` (the file that [`open_local_dockerfile`]
/// opened), whose path in the action's directory `dir` is `in_action` and whose file name is `<name>`; beside it the
/// ignore files of that Dockerfile, `<name>.dockerignore` and `<name>.containerignore`, which BuildKit and podman look
/// for beside the Dockerfile they are given ([`copy_ignore_file`]); and `context`, the tree of `dir`. The directory is opened from the workspace `work` as the
/// Dockerfile is, a link on its way followed only while it stays inside, and its tree is copied one name at a time
/// without following a link ([`crate::util::BeneathDir::copy_tree_into`]). The engine's client is then given the
/// copies, which a step cannot replace by a link to a file or a directory of this machine between the check and the
/// build. The client sends the links of the context to the builder as links, which resolves them inside the context,
/// but it opens the ignore files at the root of the context itself, following a link ([`IGNORE_FILES`]): a
/// link there is replaced by a copy of the file it leads to inside the action, or left out when it leads out
/// ([`copy_ignore_file`]). The new directory is returned, for the caller to remove after the build. v2 passes the
/// paths in the workspace.
#[cfg(unix)]
fn stage_local_build(
    into: &str,
    work: &str,
    dir: &str,
    in_action: &str,
    mut dockerfile: std::fs::File,
) -> Result<Option<String>, String> {
    use crate::util::{BeneathDir, leads_outside, path_error};
    let src = crate::util::rel(work, dir)
        .map_or(Err(std::io::Error::other(crate::util::LeadsOutside)), |r| crate::util::open_dir_beneath(work, &r))
        .map_err(|e| {
            if leads_outside(&e) {
                format!("the directory {dir} of the action resolves outside the workspace (a symlink?)")
            } else {
                path_error("open", dir, &e)
            }
        })?;
    let root = BeneathDir::open(into, "", false).map_err(|e| path_error("open", into, &e))?;
    let name = root.make_temp_dir("docker-build-").map_err(|e| path_error("mkdir", into, &e))?;
    let stage = join2(into, &name);
    let copied = (|| -> std::io::Result<()> {
        let d = root.open_dir(&name)?;
        d.make_dir("dockerfile")?;
        let file_dir = d.open_dir("dockerfile")?;
        let file_name = crate::util::base(in_action);
        std::io::copy(&mut dockerfile, &mut file_dir.create_file(&file_name, 0o644, true)?)?;
        for ext in IGNORE_FILES {
            copy_ignore_file(&src, &format!("{in_action}{ext}"), &file_dir, &format!("{file_name}{ext}"))?;
        }
        d.make_dir("context")?;
        let ctx = d.open_dir("context")?;
        src.copy_tree_into(&ctx)?;
        for name in IGNORE_FILES {
            if ctx.read_link(name).is_some() {
                ctx.remove(name);
                copy_ignore_file(&src, name, &ctx, name)?;
            }
        }
        Ok(())
    })();
    if let Err(e) = copied {
        let _ = crate::util::remove_tree(&stage);
        return Err(format!("cannot copy {dir} for the build of its image: {}", crate::util::os_text(&e)));
    }
    Ok(Some(stage))
}

/// The ignore files that the engine's client opens itself at the root of the build context, on this machine and
/// following a link: `.dockerignore` (the classic builder of docker, podman) and `.containerignore` (podman). Added to
/// the file name of a Dockerfile, they name its own ignore files, which take the place of those of the context
/// (BuildKit, podman).
#[cfg(unix)]
const IGNORE_FILES: [&str; 2] = [".dockerignore", ".containerignore"];

/// Copies the regular file at `rel` under the action's directory `src`, a link on the way followed only while it
/// stays in the action ([`crate::util::BeneathDir::open_file_beneath`]), to the new regular file `name` of `dst`.
/// Nothing is copied when there is no such file: it is missing, it is not a regular file, or a link on its way leads
/// out of the action.
#[cfg(unix)]
fn copy_ignore_file(
    src: &crate::util::BeneathDir,
    rel: &str,
    dst: &crate::util::BeneathDir,
    name: &str,
) -> std::io::Result<()> {
    let mut f = match src.open_file_beneath(rel) {
        Ok(f) => f,
        // LeadsOutside and "not a regular file" are of the kind Other
        Err(e)
            if e.kind() == std::io::ErrorKind::Other
                || matches!(e.raw_os_error(), Some(libc::ENOENT | libc::ENOTDIR | libc::ELOOP)) =>
        {
            return Ok(());
        }
        Err(e) => return Err(e),
    };
    std::io::copy(&mut f, &mut dst.create_file(name, 0o644, true)?)?;
    Ok(())
}

/// Where steps do not run, the build reads the action as it is.
#[cfg(not(unix))]
fn stage_local_build(
    _into: &str,
    _work: &str,
    _dir: &str,
    _in_action: &str,
    _dockerfile: std::fs::File,
) -> Result<Option<String>, String> {
    Ok(None)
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

    /// The build of a local action reads copies that the runner made from what it checked, in a directory of its own:
    /// a step that afterwards replaces the Dockerfile, a directory of the action or the action itself by a link to
    /// a file or a directory of this machine does not have the engine's client read it. Links inside the action are
    /// copied as links, named pipes are left out, and a directory of the action that leads out of the workspace is
    /// refused.
    #[test]
    fn local_build_reads_copies() {
        use std::os::unix::fs::{PermissionsExt, symlink};
        let t = crate::fetch::tests::TempDir::new();
        let s = |p: &std::path::Path| p.to_str().unwrap().to_string();
        let (work, act, runner, secret) =
            (t.0.join("work"), t.0.join("work/act"), t.0.join("runner"), t.0.join("secret"));
        for d in [&act.join("sub"), &runner, &secret] {
            std::fs::create_dir_all(d).unwrap();
        }
        std::fs::write(secret.join("id_rsa"), "SECRET\n").unwrap();
        std::fs::write(act.join("Dockerfile"), "FROM scratch\nCOPY sub/run.sh /\n").unwrap();
        std::fs::write(act.join("sub/run.sh"), "#!/bin/sh\n").unwrap();
        std::fs::set_permissions(act.join("sub/run.sh"), std::fs::Permissions::from_mode(0o755)).unwrap();
        symlink("sub/run.sh", act.join("entry")).unwrap();
        let fifo = std::ffi::CString::new(s(&act.join("pipe"))).unwrap();
        // SAFETY: a valid C string
        assert_eq!(unsafe { libc::mkfifo(fifo.as_ptr(), 0o600) }, 0);
        let ra = crate::action::ResolvedAction { dir: s(&act), local: true, ..Default::default() };
        let (w, df) = (s(&work), s(&act.join("Dockerfile")));
        let (file, dir, stage) = super::build_inputs(&s(&runner), &w, &ra, &df).unwrap();
        // a background step swaps the Dockerfile and a directory of the action for links out
        std::fs::remove_file(act.join("Dockerfile")).unwrap();
        symlink(secret.join("id_rsa"), act.join("Dockerfile")).unwrap();
        std::fs::remove_dir_all(act.join("sub")).unwrap();
        symlink(&secret, act.join("sub")).unwrap();
        assert_eq!(std::fs::read_to_string(&file).unwrap(), "FROM scratch\nCOPY sub/run.sh /\n");
        let d = std::path::Path::new(&dir);
        assert_eq!(std::fs::read_to_string(d.join("Dockerfile")).unwrap(), "FROM scratch\nCOPY sub/run.sh /\n");
        assert_eq!(std::fs::read_to_string(d.join("sub/run.sh")).unwrap(), "#!/bin/sh\n");
        assert_eq!(std::fs::metadata(d.join("sub/run.sh")).unwrap().permissions().mode() & 0o111, 0o111);
        assert!(std::fs::symlink_metadata(d.join("sub")).unwrap().is_dir(), "the copy of sub is not a directory");
        assert!(!d.join("sub/id_rsa").exists(), "the copy holds a file of the linked directory");
        assert_eq!(std::fs::read_link(d.join("entry")).unwrap(), std::path::Path::new("sub/run.sh"));
        assert!(std::fs::symlink_metadata(d.join("pipe")).is_err(), "the named pipe was copied");
        let stage = stage.expect("no copies were made");
        assert!(file.starts_with(&stage) && dir.starts_with(&stage), "{file} {dir} {stage}");
        assert!(stage.starts_with(&s(&runner)), "{stage}");
        crate::util::remove_tree(&stage).unwrap();
        // an action directory that a step made a link out of the workspace is not copied
        std::fs::write(secret.join("Dockerfile"), "FROM scratch\n").unwrap();
        std::fs::rename(&act, t.0.join("old")).unwrap();
        symlink(&secret, &act).unwrap();
        let f = std::fs::File::open(secret.join("Dockerfile")).unwrap();
        let err = super::stage_local_build(&s(&runner), &w, &s(&act), "Dockerfile", f).unwrap_err();
        assert!(err.contains("resolves outside the workspace"), "{err}");
        assert_eq!(std::fs::read_dir(&runner).unwrap().count(), 0, "copies were left behind");
    }

    /// The engine's client opens the ignore files at the root of the context itself, following a link, so in the
    /// copy they are never links: one that leads to a file inside the action becomes a copy of that file, and one
    /// that leads out of the action, to a file of this machine or of the workspace, is left out.
    #[test]
    fn local_build_context_ignore_files_are_not_links() {
        use std::os::unix::fs::symlink;
        let t = crate::fetch::tests::TempDir::new();
        let s = |p: &std::path::Path| p.to_str().unwrap().to_string();
        let (work, act, runner, secret) =
            (t.0.join("work"), t.0.join("work/act"), t.0.join("runner"), t.0.join("secret"));
        for d in [&act.join("sub"), &runner, &secret] {
            std::fs::create_dir_all(d).unwrap();
        }
        std::fs::write(secret.join("id_rsa"), "SECRET\n").unwrap();
        std::fs::write(work.join("shared.ignore"), "WORKSPACE\n").unwrap();
        std::fs::write(act.join("Dockerfile"), "FROM scratch\n").unwrap();
        std::fs::write(act.join("sub/ignore"), "*.md\n").unwrap();
        let df = s(&act.join("Dockerfile"));
        let ra = crate::action::ResolvedAction { dir: s(&act), local: true, ..Default::default() };
        for (target, want) in [
            (secret.join("id_rsa"), None),
            (std::path::PathBuf::from("../../secret/id_rsa"), None),
            (std::path::PathBuf::from("../shared.ignore"), None),
            (std::path::PathBuf::from("sub/ignore"), Some("*.md\n")),
        ] {
            for name in super::IGNORE_FILES {
                let _ = std::fs::remove_file(act.join(name));
                symlink(&target, act.join(name)).unwrap();
            }
            let (_, dir, stage) = super::build_inputs(&s(&runner), &s(&work), &ra, &df).unwrap();
            for name in super::IGNORE_FILES {
                let p = std::path::Path::new(&dir).join(name);
                let what = format!("{name} -> {}", target.display());
                match want {
                    None => assert!(std::fs::symlink_metadata(&p).is_err(), "{what} was copied"),
                    Some(w) => {
                        assert!(std::fs::symlink_metadata(&p).unwrap().is_file(), "{what} is not a regular file");
                        assert_eq!(std::fs::read_to_string(&p).unwrap(), w, "{what}");
                    }
                }
            }
            crate::util::remove_tree(&stage.unwrap()).unwrap();
        }
    }

    /// BuildKit and podman look for the ignore files of a Dockerfile beside the Dockerfile they are given: the copy
    /// keeps its file name and has copies of `build.Dockerfile.dockerignore` and `build.Dockerfile.containerignore`
    /// beside it, as regular files, the one behind a link only while the link stays in the action.
    #[test]
    fn local_build_keeps_the_ignore_files_of_the_dockerfile() {
        use std::os::unix::fs::symlink;
        let t = crate::fetch::tests::TempDir::new();
        let s = |p: &std::path::Path| p.to_str().unwrap().to_string();
        let (work, act, runner) = (t.0.join("work"), t.0.join("work/act"), t.0.join("runner"));
        for d in [&act.join("docker"), &runner] {
            std::fs::create_dir_all(d).unwrap();
        }
        std::fs::write(act.join("docker/build.Dockerfile"), "FROM scratch\n").unwrap();
        std::fs::write(act.join("docker/build.Dockerfile.dockerignore"), "secret.txt\n").unwrap();
        std::fs::write(act.join("rules"), "*.md\n").unwrap();
        symlink("../rules", act.join("docker/build.Dockerfile.containerignore")).unwrap();
        let df = s(&act.join("docker/build.Dockerfile"));
        let ra = crate::action::ResolvedAction { dir: s(&act), local: true, ..Default::default() };
        let (file, _, stage) = super::build_inputs(&s(&runner), &s(&work), &ra, &df).unwrap();
        let file = std::path::Path::new(&file);
        assert_eq!(file.file_name().unwrap(), "build.Dockerfile");
        assert_eq!(std::fs::read_to_string(file).unwrap(), "FROM scratch\n");
        for (ext, want) in [(".dockerignore", "secret.txt\n"), (".containerignore", "*.md\n")] {
            let p = file.with_file_name(format!("build.Dockerfile{ext}"));
            assert!(std::fs::symlink_metadata(&p).unwrap().is_file(), "{} is not a regular file", p.display());
            assert_eq!(std::fs::read_to_string(&p).unwrap(), want, "{}", p.display());
        }
        crate::util::remove_tree(&stage.unwrap()).unwrap();
        // a link that leads out of the action is left out
        std::fs::remove_file(act.join("docker/build.Dockerfile.containerignore")).unwrap();
        std::fs::write(work.join("rules"), "*.md\n").unwrap();
        symlink("../../rules", act.join("docker/build.Dockerfile.containerignore")).unwrap();
        let (file, _, stage) = super::build_inputs(&s(&runner), &s(&work), &ra, &df).unwrap();
        let p = std::path::Path::new(&file).with_file_name("build.Dockerfile.containerignore");
        assert!(std::fs::symlink_metadata(&p).is_err(), "{} was copied", p.display());
        crate::util::remove_tree(&stage.unwrap()).unwrap();
    }
}
