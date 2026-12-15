//! The port of docker_cli.go: the images that a script pulls with the docker or podman command line: `docker run
//! IMAGE`, `docker create IMAGE` and `docker pull IMAGE` (and the forms `docker container run`, `docker image
//! pull`). The options are read only as far as they are known: an option which is not known could take the image as
//! its value, so the command is then not read at all, and no image is guessed.

use std::collections::HashSet;
use std::sync::{Arc, LazyLock};

use jactionlint_shell::runscript::{Command, Script, Word};
use regex::Regex;

/// `dockerImage`: an image that a command of a script uses.
#[derive(Debug, Clone)]
pub struct DockerImage {
    /// The image as written: a name with an optional tag or digest.
    pub reference: String,
    /// The word of the script which holds it.
    pub word: Arc<Word>,
    /// What runs it: "docker run", "podman pull" and so on.
    pub command: String,
}

type Set = HashSet<&'static str>;

fn set_of(s: &'static str) -> Set {
    s.split_whitespace().collect()
}

/// `dockerRunValueFlags`: the options of `docker run` and `docker create` (and of podman) that take a value.
static DOCKER_RUN_VALUE_FLAGS: LazyLock<Set> = LazyLock::new(|| {
    set_of(
        "--add-host --annotation --attach --blkio-weight --blkio-weight-device --cap-add --cap-drop --cgroup-parent
--cgroupns --cidfile --cpu-period --cpu-quota --cpu-rt-period --cpu-rt-runtime --cpu-shares --cpus --cpuset-cpus --cpuset-mems
--detach-keys --device --device-cgroup-rule --device-read-bps --device-read-iops --device-write-bps --device-write-iops --dns
--dns-option --dns-search --domainname --entrypoint --env --env-file --expose --gpus --group-add --health-cmd --health-interval
--health-retries --health-start-interval --health-start-period --health-timeout --hostname --ip --ip6 --ipc --isolation
--kernel-memory --label --label-file --link --link-local-ip --log-driver --log-opt --mac-address --memory --memory-reservation
--memory-swap --memory-swappiness --mount --name --network --network-alias --oom-score-adj --pid --pids-limit --platform
--publish --pull --restart --runtime --security-opt --shm-size --stop-signal --stop-timeout --storage-opt --sysctl --tmpfs
--ulimit --user --userns --uts --volume --volume-driver --volumes-from --workdir --authfile --pod --secret --systemd --tz
--umask --timeout --cgroups --decryption-key --hostuser --mem-swap-limit --requires
--net --net-alias --cgroup-conf --rdt-class --uidmap --gidmap --subuidname --subgidname --env-merge --unsetenv --image-volume
--init-path --personality --pidfile --preserve-fds --seccomp-policy --sdnotify --passwd-entry --shm-size-systemd --stop-timeout
--healthcheck-command --healthcheck-interval --healthcheck-retries --healthcheck-start-period --healthcheck-timeout
--healthcheck-on-failure --health-on-failure --health-log-destination --health-max-log-count --health-max-log-size
--log-opt --memory-swappiness --blkio-weight-device --cpu-count --cpu-percent --io-maxbandwidth --io-maxiops --kernel-memory
--oom-score-adj --pids-limit --volumes-from --mac-address --add-host --dns --dns-opt --dns-option --dns-search
-a -c -e -h -l -m -p -u -v -w",
    )
});

/// `dockerRunBoolFlags`: the options without a value.
static DOCKER_RUN_BOOL_FLAGS: LazyLock<Set> = LazyLock::new(|| {
    set_of(
        "--detach --disable-content-trust --init --interactive --no-healthcheck --oom-kill-disable --privileged
--publish-all --quiet --read-only --rm --sig-proxy --tty --replace --help --http-proxy --read-only-tmpfs --no-hosts --passwd
--unsetenv-all --use-api-socket --oom-kill-disable --no-healthcheck --disable-content-trust
-d -i -t -P -q",
    )
});

/// `dockerPullValueFlags` and `dockerPullBoolFlags`: the options of `docker pull` and `podman pull`.
static DOCKER_PULL_VALUE_FLAGS: LazyLock<Set> = LazyLock::new(|| {
    set_of(
        "--platform --authfile --creds --arch --os --variant --cert-dir --decryption-key --signature-policy --retry --retry-delay",
    )
});
static DOCKER_PULL_BOOL_FLAGS: LazyLock<Set> =
    LazyLock::new(|| set_of("--all-tags --disable-content-trust --quiet --all-platforms -a -q"));

/// `dockerGlobalValueFlags`: the options in front of the verb of the docker command.
static DOCKER_GLOBAL_VALUE_FLAGS: LazyLock<Set> = LazyLock::new(|| {
    set_of(
        "-H --host --config -c --context -l --log-level --tlscacert --tlscert --tlskey --remote --url --connection --root --runroot --storage-driver",
    )
});
static DOCKER_GLOBAL_BOOL_FLAGS: LazyLock<Set> = LazyLock::new(|| set_of("-D --debug --tls --tlsverify --version -v"));

/// `dockerManagementCommands`: the commands which have subcommands of their own (docker image tag, docker buildx
/// build).
static DOCKER_MANAGEMENT_COMMANDS: LazyLock<Set> = LazyLock::new(|| set_of("container image builder buildx manifest"));

/// `dockerManagementValueFlags`: the options with a value between a management command and its subcommand.
static DOCKER_MANAGEMENT_VALUE_FLAGS: LazyLock<Set> =
    LazyLock::new(|| set_of("--builder --context -c --config -H --host --log-level -l"));

/// `dockerCommitValueFlags`: the options of `docker commit` which take a value.
static DOCKER_COMMIT_VALUE_FLAGS: LazyLock<Set> = LazyLock::new(|| set_of("-m --message -a --author -c --change"));

/// `imageTransports`: the transports of containers-transports(5) other than docker: the reference names a file, a
/// directory or a store and not an image of a registry.
static IMAGE_TRANSPORTS: LazyLock<Set> =
    LazyLock::new(|| set_of("docker-archive docker-daemon oci oci-archive dir containers-storage sif tarball ostree"));

/// `imageWordRe`: a word which can be a reference to an image with a tag or a registry (with a port too).
static IMAGE_WORD_RE: LazyLock<Regex> = LazyLock::new(|| {
    Regex::new(
        r"^[A-Za-z0-9][A-Za-z0-9._-]*(?::[0-9]+)?(?:/[A-Za-z0-9._-]+)*(?::[A-Za-z0-9._-]+)?(?:@sha256:[0-9a-f]+)?$",
    )
    .unwrap()
});

/// `imageIDRe`: the id of an image, which a registry does not serve.
static IMAGE_ID_RE: LazyLock<Regex> = LazyLock::new(|| Regex::new(r"^(sha256:)?[0-9a-f]{12,64}$").unwrap());

fn is_docker_cli(name: &str) -> bool {
    matches!(name, "docker" | "podman" | "nerdctl")
}

/// `builtImagesOf`: the words of the command can name an image that the repository builds: the commands of the
/// repository and of other tools do (`./build.sh app:ci`, `kind load docker-image app:ci`), and so do `docker push`
/// and `docker save`. Commands which only use an image from a registry (`docker inspect`, `docker exec`) do not.
fn built_images_of(c: &Command) -> bool {
    if is_docker_cli(&c.name) {
        return c.args.iter().any(|a| a.value == "push" || a.value == "save");
    }
    true
}

/// `dockerImagesOf`: the image of a `docker run`, `docker create` or `docker pull` command (also of podman and
/// nerdctl). `None` when the command is something else, when it uses an option which is not known, or when the image
/// is not a literal.
pub fn docker_images_of(c: &Command) -> Option<DockerImage> {
    if !is_docker_cli(&c.name) {
        return None;
    }
    let args = &c.args;
    let mut i = 0;
    // options in front of the verb
    while i < args.len() && args[i].value.starts_with('-') && args[i].value != "--" {
        let a = &args[i];
        if a.dynamic() {
            return None;
        }
        let (name, has_value) = match a.value.split_once('=') {
            Some((n, _)) => (n, true),
            None => (a.value.as_str(), false),
        };
        if has_value {
            i += 1;
        } else if DOCKER_GLOBAL_VALUE_FLAGS.contains(name) {
            i += 2;
        } else if DOCKER_GLOBAL_BOOL_FLAGS.contains(name) {
            i += 1;
        } else {
            return None;
        }
    }
    if i >= args.len() || args[i].dynamic() {
        return None;
    }
    let mut verb = args[i].value.as_str();
    i += 1;
    // docker container run, docker image pull
    if verb == "container" || verb == "image" {
        if i >= args.len() || args[i].dynamic() {
            return None;
        }
        verb = &args[i].value;
        i += 1;
    }
    let (value, boolean): (&Set, &Set) = match verb {
        "run" | "create" => (&DOCKER_RUN_VALUE_FLAGS, &DOCKER_RUN_BOOL_FLAGS),
        "pull" => (&DOCKER_PULL_VALUE_FLAGS, &DOCKER_PULL_BOOL_FLAGS),
        _ => return None,
    };
    while i < args.len() {
        let a = &args[i];
        let v = a.value.as_str();
        if v == "--" {
            i += 1;
            break;
        }
        if !v.starts_with('-') || v == "-" {
            break;
        }
        if a.dynamic() && !v.contains('=') && value.contains(v) {
            // the value of a known option is the next word, whatever it is
            i += 2;
            continue;
        }
        if v.starts_with("--") {
            let (name, has_value) = match v.split_once('=') {
                Some((n, _)) => (n, true),
                None => (v, false),
            };
            if has_value || boolean.contains(name) {
            } else if value.contains(name) {
                i += 1;
            } else {
                return None;
            }
            i += 1;
            continue;
        }
        // short options: a cluster of options without a value which can end in one with a value (-it, -itv /a:/b), or
        // an option with its value attached (-p8080:80, -eA=b)
        let b = v.as_bytes();
        for j in 1..b.len() {
            let flag = format!("-{}", b[j] as char);
            if boolean.contains(flag.as_str()) {
                continue;
            }
            if value.contains(flag.as_str()) {
                if j == b.len() - 1 {
                    i += 1; // the value is the next word
                }
                break;
            }
            return None;
        }
        i += 1;
    }
    let img = args.get(i)?;
    if img.dynamic() || img.glob || img.value.is_empty() || img.value.starts_with('-') {
        return None;
    }
    // something other than an image reference (a path of an archive, an id, scratch)
    let mut r = img.value.as_str();
    if IMAGE_ID_RE.is_match(r) || r == "scratch" {
        return None;
    }
    if r.starts_with("./")
        || r.starts_with("../")
        || r.starts_with('/')
        || r.ends_with(".tar")
        || r.ends_with(".tar.gz")
    {
        return None;
    }
    // A transport of podman names where the image is, and only docker:// is a registry (containers-transports(5))
    if let Some((t, _)) = r.split_once(':')
        && IMAGE_TRANSPORTS.contains(t)
    {
        return None;
    }
    if let Some((scheme, rest)) = r.split_once("://") {
        if scheme != "docker" || rest.is_empty() {
            return None;
        }
        r = rest;
    }
    Some(DockerImage { reference: r.to_string(), word: img.clone(), command: format!("{} {verb}", c.name) })
}

/// `localImagesOf`: the names of the images that the commands build or tag in the script (`docker build -t name`,
/// `docker tag a name`, `docker commit c name`), and whether the script loads images from an archive or builds them
/// in another way, so that the images it runs cannot be told from the ones of a registry.
pub fn local_images_of(s: &Script) -> (Vec<String>, bool) {
    let mut names = Vec::new();
    let mut unknown = false;
    for c in &s.commands {
        // The name of an image which another command gets as an argument (`./build.sh playwright:localbuild`,
        // `docker push ghcr.io/o/app:ci`, `kind load docker-image app:ci`) is one that the repository builds: only
        // the command which pulls or runs it is not a sign of that.
        if docker_images_of(c).is_none() && c.name != "echo" && c.name != "printf" && built_images_of(c) {
            for a in &c.args {
                if a.literal() && IMAGE_WORD_RE.is_match(&a.value) {
                    names.push(a.value.clone());
                }
            }
        }
        match c.name.as_str() {
            "docker" | "podman" | "nerdctl" | "buildah" | "docker-compose" | "kaniko" | "buildctl" | "earthly" => {}
            _ => continue,
        }
        let (verb, rest) = docker_subcommand(c);
        match verb.as_str() {
            "load" | "import" | "compose" | "bake" | "buildx bake" | "image load" | "image import" => unknown = true,
            "build" | "buildx build" | "builder build" | "image build" => {
                // -t is the tag of a build (and the terminal of a run, which is another subcommand)
                for (k, w) in rest.iter().enumerate() {
                    if (*w == "-t" || *w == "--tag") && k + 1 < rest.len() {
                        names.push(rest[k + 1].to_string());
                    } else if let Some(t) = w.strip_prefix("--tag=") {
                        names.push(t.to_string());
                    } else if w.len() > 2 && w.starts_with("-t") && !w.starts_with("--") && c.name != "buildah" {
                        names.push(w[2..].to_string());
                    }
                }
            }
            "tag" | "image tag" | "commit" | "container commit" => {
                // docker tag SRC DST, docker commit CONTAINER IMAGE
                let mut pos = Vec::new();
                let mut k = 0;
                while k < rest.len() {
                    let w = rest[k];
                    if !w.starts_with('-') {
                        pos.push(w);
                    } else if !w.contains('=') && DOCKER_COMMIT_VALUE_FLAGS.contains(w) && verb.ends_with("commit") {
                        k += 1; // the value of the option is not an argument
                    }
                    k += 1;
                }
                if pos.len() >= 2 {
                    names.push(pos[1].to_string());
                }
            }
            _ => {}
        }
        if matches!(c.name.as_str(), "docker-compose" | "buildah" | "kaniko" | "buildctl" | "earthly") {
            unknown = true;
        }
    }
    (names, unknown)
}

/// `dockerSubcommand`: the subcommand of a docker, podman or nerdctl command, after its global options: "run",
/// "build", or two words for "buildx build", "image tag", and so on, with the words after it. It is "" for a command
/// whose global options it does not know.
fn docker_subcommand(c: &Command) -> (String, Vec<&str>) {
    let words: Vec<&str> = c.args.iter().map(|a| a.value.as_str()).collect();
    // the index of the first word from i which is not an option or the value of one. An option which is not known
    // ends the reading: the subcommand is not known then.
    let skip_flags = |mut i: usize, value: &Set| -> Option<usize> {
        while i < words.len() && words[i].starts_with('-') && words[i] != "--" {
            let (name, has_value) = match words[i].split_once('=') {
                Some((n, _)) => (n, true),
                None => (words[i], false),
            };
            if has_value || DOCKER_GLOBAL_BOOL_FLAGS.contains(name) {
                i += 1;
            } else if value.contains(name) {
                i += 2;
            } else {
                return None;
            }
        }
        Some(i)
    };
    let Some(mut i) = skip_flags(0, &DOCKER_GLOBAL_VALUE_FLAGS) else { return (String::new(), Vec::new()) };
    if i >= words.len() {
        return (String::new(), Vec::new());
    }
    let mut verb = words[i].to_string();
    i += 1;
    if DOCKER_MANAGEMENT_COMMANDS.contains(verb.as_str()) {
        // docker buildx --builder name build: the options of the management command come before its subcommand
        match skip_flags(i, &DOCKER_MANAGEMENT_VALUE_FLAGS) {
            Some(j) if j < words.len() => i = j,
            _ => return (String::new(), Vec::new()),
        }
        verb = format!("{verb} {}", words[i]);
        i += 1;
    }
    (verb, words.get(i..).map(<[&str]>::to_vec).unwrap_or_default())
}
