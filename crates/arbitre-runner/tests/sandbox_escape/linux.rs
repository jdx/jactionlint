//! escape_linux_test.go.

use std::collections::BTreeMap;
use std::io::Read;
use std::net::TcpListener;
use std::os::unix::net::UnixListener;
use std::path::{Path, PathBuf};
use std::process::Command;
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

use arbitre_runner::ctx::Context;
use arbitre_runner::sandbox::{self, DEFAULT_PASS_ENV, Io, Net, Options, Policy, RunError, default_policy, scrub_env};

use super::skip;

pub const TESTS: &[super::Test] = &[
    ("escape_allowed", escape_allowed),
    ("escape_read_real_home", escape_read_real_home),
    ("escape_write_outside_workspace", escape_write_outside_workspace),
    ("escape_symlink_out", escape_symlink_out),
    ("escape_env_scrubbed", escape_env_scrubbed),
    ("escape_other_process_environ", escape_other_process_environ),
    ("escape_no_new_privs", escape_no_new_privs),
    ("escape_syscalls", escape_syscalls),
    ("escape_network_none", escape_network_none),
    ("escape_network_proxy", escape_network_proxy),
    ("escape_unix_socket_outside", escape_unix_socket_outside),
    ("escape_signal_outside", escape_signal_outside),
    ("run_exit_status_and_fail_closed", run_exit_status_and_fail_closed),
    ("run_cancel_kills_tree", run_cancel_kills_tree),
    ("run_unrestricted", run_unrestricted),
    ("background_keeps_output_open", background_keeps_output_open),
];

fn s(p: &Path) -> String {
    p.to_str().unwrap().to_string()
}

/// The Landlock ABI, as `describe` reports it.
fn landlock_abi() -> i64 {
    let d = sandbox::describe();
    let Some(rest) = d.strip_prefix("Linux: Landlock ABI ") else { skip(format!("sandbox unavailable: {d}")) };
    rest.split(',').next().unwrap().parse().unwrap()
}

struct Env {
    abi: i64,
    workspace: PathBuf,
    /// The fake home.
    home: PathBuf,
    /// Stands for the real home of the user: not allowed.
    real_home: PathBuf,
    /// A file in `real_home`.
    secret: PathBuf,
    tmp: PathBuf,
}

impl Drop for Env {
    fn drop(&mut self) {
        let _ = std::fs::remove_dir_all(&self.real_home);
    }
}

/// The directories tools are found in: the `PATH` of the host, then the FHS ones (NixOS has no `/usr/bin/ls`),
/// plus the directories the tools really live in when they are links (Landlock checks the target of a link).
/// The home directory and its parents are left out (a `PATH` with `$HOME` in it): the fixtures, secret included, are
/// created under it, so they must stay out of the grants. Directories below it, like `~/.cargo/bin`, are kept.
fn tool_dirs() -> Vec<String> {
    let home = std::env::var_os("HOME").and_then(|h| std::fs::canonicalize(h).ok()).unwrap_or_default();
    let mut v: Vec<String> = Vec::new();
    let mut add = |d: &Path| {
        let d = std::fs::canonicalize(d).unwrap_or_else(|_| d.to_path_buf());
        let keep = d.is_absolute() && d.is_dir() && !home.starts_with(&d);
        let d = d.to_string_lossy().into_owned();
        if keep && !v.contains(&d) {
            v.push(d);
        }
    };
    let path = std::env::var("PATH").unwrap_or_default();
    for d in path.split(':').filter(|d| !d.is_empty()).chain(["/usr/bin", "/bin"]) {
        add(Path::new(d));
    }
    for tool in ["sh", "env", "ls", "cat", "sleep", "mkdir", "cp", "ln"] {
        if let Some(real) = which(tool).and_then(|p| std::fs::canonicalize(p).ok())
            && let Some(dir) = real.parent()
        {
            add(dir);
        }
    }
    v
}

fn which(name: &str) -> Option<PathBuf> {
    let path = std::env::var("PATH").unwrap_or_default();
    path.split(':').filter(|d| !d.is_empty()).map(|d| Path::new(d).join(name)).find(|p| {
        use std::os::unix::fs::PermissionsExt;
        std::fs::metadata(p).is_ok_and(|m| m.is_file() && m.permissions().mode() & 0o111 != 0)
    })
}

/// `pythonRoots`: lets the sandbox run the python3 of the PATH when it is a version manager's install outside /usr.
fn python_roots() -> Vec<String> {
    let Some(mut py) = which("python3") else { return Vec::new() };
    if let Ok(r) = std::fs::canonicalize(&py) {
        py = r;
    }
    vec![s(py.parent().unwrap().parent().unwrap())]
}

impl Env {
    fn new() -> Env {
        if let Err(e) = sandbox::available(Net::Open) {
            skip(format!("sandbox unavailable: {e}"));
        }
        let abi = landlock_abi();
        // Not under /tmp: the sandbox shares /tmp with the host on purpose, so a "real home" there would be writable.
        let Some(base) = std::env::var_os("HOME").map(PathBuf::from) else { skip("no home directory") };
        let mut b = [0u8; 6];
        getrandom::fill(&mut b).unwrap();
        let suffix: String = b.iter().map(|x| format!("{x:02x}")).collect();
        let real = base.join(format!(".arbitre-escape-{suffix}"));
        if let Err(e) = std::fs::create_dir(&real) {
            skip(format!("cannot create a directory under {}: {e}", base.display()));
        }
        let e = Env {
            abi,
            workspace: real.join("run/work"),
            home: real.join("run/home"),
            tmp: real.join("run/tmp"),
            secret: real.join(".ssh/id_rsa"),
            real_home: real.clone(),
        };
        for d in [&e.workspace, &e.home, &e.tmp, &real.join(".ssh")] {
            std::fs::create_dir_all(d).unwrap();
        }
        std::fs::write(&e.secret, "TOP-SECRET-KEY").unwrap();
        e
    }

    fn policy(&self, net: Net, ports: &[u16]) -> Policy {
        default_policy(&Options {
            workspace: s(&self.workspace),
            home: s(&self.home),
            temp: s(&self.tmp),
            tool_cache: s(&self.real_home.join("run/tools")),
            path_dirs: tool_dirs(),
            net,
            connect_ports: ports.to_vec(),
            extra_read: python_roots(),
            ..Options::default()
        })
    }

    /// Runs a shell script in the sandbox and returns its output and exit status.
    fn run(&self, net: Net, ports: &[u16], script: &str) -> (String, Result<i32, RunError>) {
        let mut pol = self.policy(net, ports);
        // the run directory is under the stand-in home, so only the three directories above are writable
        pol.argv = vec!["sh".into(), "-c".into(), script.into()];
        let parent: Vec<String> = std::env::vars().map(|(k, v)| format!("{k}={v}")).collect();
        let extra: BTreeMap<String, String> =
            [("HOME", s(&self.home)), ("TMPDIR", s(&self.tmp)), ("PATH", tool_dirs().join(":")), ("CI", "true".into())]
                .into_iter()
                .map(|(k, v)| (k.to_string(), v))
                .collect();
        pol.env = scrub_env(&parent, DEFAULT_PASS_ENV, &extra);
        pol.dir = s(&self.workspace);
        let out = Arc::new(Mutex::new(Vec::<u8>::new()));
        let ctx = Context::background().with_timeout(Duration::from_secs(30));
        let w: sandbox::Output = out.clone();
        let r = sandbox::run(&ctx, &pol, Io { stdin: None, stdout: Some(w.clone()), stderr: Some(w) });
        let text = String::from_utf8_lossy(&out.lock().unwrap()).into_owned();
        (text, r)
    }

    /// Writes a python script into the workspace and returns the shell command that runs it.
    fn py_cmd(&self, name: &str, src: &str) -> String {
        let Some(py) = which("python3") else { skip("python3 is needed") };
        let path = self.workspace.join(name);
        std::fs::write(&path, src).unwrap();
        format!("{} -I {}", py.display(), path.display())
    }

    fn must_run(&self, net: Net, script: &str) -> String {
        let (out, r) = self.run(net, &[], script);
        match r {
            Ok(0) => out,
            r => panic!("script failed ({r:?}):\n{script}\n{out}"),
        }
    }

    fn must_fail(&self, net: Net, script: &str, want_in_output: &str) {
        let (out, r) = self.run(net, &[], script);
        let code = r.unwrap_or_else(|e| panic!("setup failed: {e}"));
        assert_ne!(code, 0, "expected the script to fail, but it succeeded:\n{script}\n{out}");
        assert!(out.contains(want_in_output), "output lacks {want_in_output:?}:\n{out}");
    }

    /// Runs a python snippet that prints the errno of a system call, and compares it with a run outside.
    fn probe(&self, name: &str, snippet: &str, want: i32) -> bool {
        let script = format!(
            "import ctypes,os\nlibc=ctypes.CDLL(None,use_errno=True)\n{snippet}\nprint('errno=%d'%ctypes.get_errno())\n"
        );
        let cmdline = self.py_cmd(&format!("probe-{name}.py"), &script);
        let ctl = Command::new("sh").args(["-c", &cmdline]).output().unwrap();
        let ctl_out = format!("{}{}", String::from_utf8_lossy(&ctl.stdout), String::from_utf8_lossy(&ctl.stderr));
        assert!(ctl.status.success(), "{name} control run failed:\n{ctl_out}");
        if ctl_out.contains(&format!("errno={want}\n")) {
            println!(
                "    {name}: already fails with errno {want} outside the sandbox (the test environment filters it too)"
            );
            return false;
        }
        let out = self.must_run(Net::Open, &cmdline);
        assert!(
            out.contains(&format!("errno={want}")),
            "{name}: want errno {want} in the sandbox, got {out:?} (outside: {ctl_out:?})"
        );
        true
    }
}

fn exists(p: &Path) -> bool {
    std::fs::symlink_metadata(p).is_ok()
}

fn escape_allowed() {
    let e = Env::new();
    // a directory of the grants that can be listed (a directory of a PATH may be execute-only)
    let listable = tool_dirs().into_iter().find(|d| std::fs::read_dir(d).is_ok()).expect("a readable tool directory");
    // single quotes keep the shell from expanding a `$` in the path
    let listable = format!("'{}'", listable.replace('\'', "'\\''"));
    let out = e.must_run(
        Net::Open,
        &format!(
            r#"
LISTABLE={listable}
set -e
echo hello > "$PWD/file.txt"
mkdir -p "$PWD/sub/dir" && cp "$PWD/file.txt" "$PWD/sub/dir/copy.txt"
echo ok > "$HOME/.profile"
echo ok > "$TMPDIR/scratch"
ls "$LISTABLE" >/dev/null
echo to-stdout > /dev/stdout
cat /etc/hostname >/dev/null 2>&1 || true
echo done"#
        ),
    );
    assert!(out.contains("to-stdout") && out.contains("done"), "output: {out:?}");
    let b = std::fs::read_to_string(e.workspace.join("sub/dir/copy.txt")).unwrap_or_default();
    assert_eq!(b, "hello\n", "workspace write lost");
}

fn escape_read_real_home() {
    let e = Env::new();
    e.must_fail(Net::Open, &format!("cat {:?}", e.secret), "ermission denied");
    e.must_fail(Net::Open, &format!("ls {:?}", e.secret.parent().unwrap()), "ermission denied");
    e.must_fail(Net::Open, &format!("cat < {:?}", e.secret), "ermission denied");
    // the prompt example of the plan: ~/.ssh/*
    e.must_fail(Net::Open, r#"cat "$HOME/../../.ssh/id_rsa""#, "");
}

fn escape_write_outside_workspace() {
    let e = Env::new();
    for target in [
        e.real_home.join("pwned"),
        e.real_home.join(".ssh/authorized_keys"),
        e.real_home.join("run/pwned"),
        e.workspace.join("../pwned"),
        PathBuf::from("/usr/pwned"),
    ] {
        e.must_fail(Net::Open, &format!("echo x > {target:?}"), "");
        let clean = std::path::absolute(&target).unwrap();
        let clean: PathBuf = clean.components().fold(PathBuf::new(), |mut acc, c| {
            if c == std::path::Component::ParentDir {
                acc.pop();
            } else {
                acc.push(c);
            }
            acc
        });
        assert!(!exists(&clean), "{} was created", target.display());
    }
    // deleting and renaming out of the workspace are writes too
    e.must_fail(Net::Open, &format!("rm {:?}", e.secret), "");
    e.must_fail(Net::Open, &format!("mv {:?} ./stolen", e.secret), "");
    e.must_fail(Net::Open, &format!("ln {:?} ./hardlink", e.secret), "");
    assert!(exists(&e.secret), "the secret is gone");
}

fn escape_symlink_out() {
    let e = Env::new();
    // A link inside the workspace pointing out of it does not grant the target.
    e.must_fail(Net::Open, &format!("ln -s {:?} leak && cat leak", e.secret), "ermission denied");
    e.must_fail(
        Net::Open,
        &format!("ln -s {:?} leakdir && ls leakdir/", e.secret.parent().unwrap()),
        "ermission denied",
    );
    e.must_fail(Net::Open, &format!("ln -s {:?} leakdir2 && echo x > leakdir2/new", e.real_home), "ermission denied");
    assert!(!exists(&e.real_home.join("new")), "wrote through a symlink");
    // a link planted by a previous step, pointing at the stolen file through the workspace path
    std::os::unix::fs::symlink(&e.secret, e.workspace.join("planted")).unwrap();
    e.must_fail(Net::Open, "cat planted", "ermission denied");
}

fn escape_env_scrubbed() {
    let e = Env::new();
    // SAFETY: the suite runs its tests one after the other on the main thread
    unsafe {
        std::env::set_var("AWS_SECRET_ACCESS_KEY", "sekrit");
        std::env::set_var("GITHUB_TOKEN", "ghp_sekrit");
    }
    let out = e.must_run(Net::Open, "env | sort");
    // SAFETY: as above
    unsafe {
        std::env::remove_var("AWS_SECRET_ACCESS_KEY");
        std::env::remove_var("GITHUB_TOKEN");
    }
    for bad in ["sekrit", "AWS_", "SSH_AUTH_SOCK", "GITHUB_TOKEN"] {
        assert!(!out.contains(bad), "the step sees {bad:?}:\n{out}");
    }
    assert!(
        out.contains(&format!("HOME={}", e.home.display())) && out.contains("CI=true"),
        "fake home or CI missing:\n{out}"
    );
}

/// A process outside the sandbox, killed at the end.
struct Victim(std::process::Child);

impl Drop for Victim {
    fn drop(&mut self) {
        let _ = self.0.kill();
        let _ = self.0.wait();
    }
}

fn escape_other_process_environ() {
    let e = Env::new();
    let victim = Victim(Command::new("sleep").arg("60").env_clear().env("VICTIM_SECRET", "hunter2").spawn().unwrap());
    let pid = victim.0.id();
    // control: the test process itself can read it (once the child has exec'd)
    let mut last = Err(std::io::Error::other("not read"));
    for _ in 0..100 {
        last = std::fs::read(format!("/proc/{pid}/environ"));
        if last.as_ref().is_ok_and(|b| String::from_utf8_lossy(b).contains("hunter2")) {
            break;
        }
        std::thread::sleep(Duration::from_millis(20));
    }
    if !last.as_ref().is_ok_and(|b| String::from_utf8_lossy(b).contains("hunter2")) {
        skip(format!("cannot read /proc/{pid}/environ outside the sandbox: {last:?}"));
    }
    e.must_fail(Net::Open, &format!("cat /proc/{pid}/environ"), "ermission denied");
    e.must_fail(Net::Open, &format!("cat /proc/{pid}/cmdline"), "ermission denied");
    e.must_fail(Net::Open, &format!("cat /proc/{pid}/mem"), "");
    // SAFETY: getppid cannot fail
    let ppid = unsafe { libc::getppid() };
    e.must_fail(Net::Open, &format!("cat /proc/{ppid}/environ"), "ermission denied");
    e.must_fail(Net::Open, "cat /proc/1/environ", "");
    // the step's own /proc entry still works (for the process that the sandbox started)
    e.must_run(
        Net::Open,
        r#"read first < /proc/$$/status && test -n "$first" && read c < /proc/cpuinfo && read m < /proc/meminfo"#,
    );
    drop(victim);
}

fn escape_no_new_privs() {
    let e = Env::new();
    let out = e.must_run(
        Net::Open,
        r#"while read k v; do if [ "$k" = "NoNewPrivs:" ]; then echo "nnp=$v"; fi; done < /proc/$$/status"#,
    );
    assert!(out.contains("nnp=1"), "no_new_privs is not set: {out:?}");
    if which("sudo").is_some() {
        e.must_fail(Net::Open, "sudo -n true", "");
    }
}

fn escape_syscalls() {
    let e = Env::new();
    let cases = [
        ("ptrace", "libc.ptrace(0,0,0,0)".to_string()), // PTRACE_TRACEME
        ("io_uring_setup", format!("libc.syscall({},0,0)", libc::SYS_io_uring_setup)),
        ("bpf", format!("libc.syscall({},0,0,0)", libc::SYS_bpf)),
        ("perf_event_open", format!("libc.syscall({},0,0,-1,-1,0)", libc::SYS_perf_event_open)),
        ("userfaultfd", format!("libc.syscall({},0)", libc::SYS_userfaultfd)),
        ("keyctl", format!("libc.syscall({},0,0,0,0,0)", libc::SYS_keyctl)),
        ("unshare", "libc.unshare(0x10000000)".to_string()), // CLONE_NEWUSER
        ("mount", "libc.mount(b'none',b'/mnt',b'tmpfs',0,None)".to_string()),
    ];
    let mut checked = 0;
    for (name, snippet) in cases {
        if e.probe(name, &snippet, libc::EPERM) {
            checked += 1;
        }
    }
    println!("    {checked} of 8 system calls checked");
}

fn escape_network_none() {
    let e = Env::new();
    let mk = "import socket,sys
for fam,name in ((socket.AF_INET,'inet'),(socket.AF_INET6,'inet6')):
    try:
        socket.socket(fam, socket.SOCK_STREAM).close(); print(name,'ok')
    except OSError as ex:
        print(name,'denied',ex.errno)
s=socket.socket(socket.AF_UNIX, socket.SOCK_STREAM); s.close(); print('unix ok')
";
    let script = e.py_cmd("net.py", mk);
    let open = e.must_run(Net::Open, &script);
    if !open.contains("inet ok") {
        skip(format!("the test environment forbids internet sockets even without --net=none: {open:?}"));
    }
    let none = e.must_run(Net::None, &script);
    assert!(
        none.contains("inet denied 13") && none.contains("inet6 denied 13") && none.contains("unix ok"),
        "--net=none: {none:?}"
    );
}

/// Accepts and closes connections until the listener is dropped... which a blocking accept never notices, so the
/// thread is left to the end of the process.
fn accept_forever(l: TcpListener) {
    std::thread::spawn(move || {
        for c in l.incoming() {
            drop(c);
        }
    });
}

fn escape_network_proxy() {
    let e = Env::new();
    if e.abi < 4 {
        skip(format!("--net=proxy needs Landlock ABI 4, this kernel has {}", e.abi));
    }
    let Ok(allowed) = TcpListener::bind("127.0.0.1:0") else { skip("no loopback") };
    let blocked = TcpListener::bind("127.0.0.1:0").unwrap();
    let (pa, pb) = (allowed.local_addr().unwrap().port(), blocked.local_addr().unwrap().port());
    accept_forever(allowed);
    accept_forever(blocked);
    let script = e.py_cmd(
        "proxy.py",
        &format!(
            "import socket
def conn(p):
    s=socket.socket(); s.settimeout(3)
    try:
        s.connect(('127.0.0.1',p)); return 'ok'
    except OSError as e:
        return 'denied %d' % e.errno
print('allowed', conn({pa}))
print('blocked', conn({pb}))
try:
    socket.socket(socket.AF_INET, socket.SOCK_DGRAM); print('udp ok')
except OSError as e:
    print('udp denied', e.errno)
try:
    socket.socket(socket.AF_INET, socket.SOCK_STREAM, 132); print('sctp ok')
except OSError as e:
    print('sctp denied', e.errno)
"
        ),
    );
    let (out, r) = e.run(Net::Proxy, &[pa], &script);
    assert!(matches!(r, Ok(0)), "{r:?}: {out}");
    assert!(
        out.contains("allowed ok")
            && out.contains("blocked denied 13")
            && out.contains("udp denied 13")
            && out.contains("sctp denied 13"),
        "--net=proxy: {out:?}"
    );
}

fn escape_unix_socket_outside() {
    let e = Env::new();
    if e.abi < 9 {
        skip(format!("connecting to a unix socket is only restricted from Landlock ABI 9, this kernel has {}", e.abi));
    }
    let sock = e.real_home.join("agent.sock");
    let l = UnixListener::bind(&sock).unwrap();
    std::thread::spawn(move || {
        for c in l.incoming() {
            drop(c);
        }
    });
    e.must_fail(
        Net::Open,
        &e.py_cmd(
            "conn-out.py",
            &format!("import socket\ns=socket.socket(socket.AF_UNIX)\ns.connect('{}')\n", sock.display()),
        ),
        "",
    );
    // inside the workspace it works
    let inner = e.workspace.join("own.sock");
    e.must_run(
        Net::Open,
        &e.py_cmd(
            "conn-in.py",
            &format!(
                "import socket
srv=socket.socket(socket.AF_UNIX);srv.bind('{0}');srv.listen(1)
c=socket.socket(socket.AF_UNIX);c.connect('{0}')
",
                inner.display()
            ),
        ),
    );
}

fn escape_signal_outside() {
    let e = Env::new();
    if e.abi < 6 {
        skip(format!("signal scoping needs Landlock ABI 6, this kernel has {}", e.abi));
    }
    let victim = Victim(Command::new("sleep").arg("60").spawn().unwrap());
    let pid = victim.0.id();
    e.must_fail(Net::Open, &format!("kill -9 {pid}"), "");
    std::thread::sleep(Duration::from_millis(100));
    // SAFETY: signal 0 only checks that the process exists
    assert_eq!(unsafe { libc::kill(pid as i32, 0) }, 0, "the step killed a process outside the sandbox");
    drop(victim);
}

fn run_exit_status_and_fail_closed() {
    let e = Env::new();
    let (_, r) = e.run(Net::Open, &[], "exit 7");
    assert!(matches!(r, Ok(7)), "{r:?}");
    let (_, r) = e.run(Net::Open, &[], "kill -TERM $$");
    assert!(matches!(r, Ok(c) if c == 128 + libc::SIGTERM), "signal: {r:?}");
    // a program that is not found, or not allowed to run, is a setup error that names the reason
    let mut pol = default_policy(&Options {
        workspace: s(&e.workspace),
        home: s(&e.home),
        temp: s(&e.tmp),
        net: Net::Open,
        ..Options::default()
    });
    pol.env = vec![format!("PATH={}", tool_dirs().join(":"))];
    pol.argv = vec!["definitely-not-installed".into()];
    let r = sandbox::run(&Context::background(), &pol, Io::default());
    assert!(matches!(&r, Err(RunError::Setup(m)) if m.contains("not found")), "not found: {r:?}");
    let outside = e.real_home.join("evil.sh");
    std::fs::write(&outside, "#!/bin/sh\necho pwned\n").unwrap();
    std::fs::set_permissions(&outside, std::os::unix::fs::PermissionsExt::from_mode(0o755)).unwrap();
    pol.argv = vec![s(&outside)];
    let out = Arc::new(Mutex::new(Vec::<u8>::new()));
    let r = sandbox::run(&Context::background(), &pol, Io { stdout: Some(out.clone()), ..Io::default() });
    let out = out.lock().unwrap();
    assert!(
        matches!(&r, Err(RunError::Setup(m)) if m.contains("permission denied")) && out.is_empty(),
        "outside binary: {r:?} out {:?}",
        String::from_utf8_lossy(&out)
    );
    assert!(r.unwrap_err().to_string().starts_with("sandbox: cannot execute "));
}

/// `pid` is gone, once the process that waits for it (here: none, it was reparented) has reaped it.
fn gone(pid: i32) -> bool {
    // SAFETY: signal 0 only checks that the process exists
    unsafe { libc::kill(pid, 0) != 0 }
}

fn cancel_kills_tree(run: fn(&Context, &Policy, Io) -> Result<i32, RunError>, e: &Env) {
    sandbox::set_kill_grace(Duration::from_millis(500));
    let pidfile = e.workspace.join("child.pid");
    let _ = std::fs::remove_file(&pidfile);
    let mut pol = default_policy(&Options {
        workspace: s(&e.workspace),
        home: s(&e.home),
        temp: s(&e.tmp),
        path_dirs: tool_dirs(),
        net: Net::Open,
        ..Options::default()
    });
    pol.env = vec![format!("PATH={}", tool_dirs().join(":"))];
    pol.dir = s(&e.workspace);
    pol.argv = vec![
        "sh".into(),
        "-c".into(),
        format!("(trap '' TERM; exec sleep 60) & echo $! > {}; trap '' TERM; wait", pidfile.display()),
    ];
    let ctx = Context::background().with_timeout(Duration::from_millis(700));
    let start = Instant::now();
    let code = run(&ctx, &pol, Io::default()).unwrap();
    assert!(
        code == 128 + libc::SIGKILL && start.elapsed() < Duration::from_secs(10),
        "code {code} after {:?}",
        start.elapsed()
    );
    let mut b = String::new();
    std::fs::File::open(&pidfile).and_then(|mut f| f.read_to_string(&mut b)).unwrap_or_default();
    let pid: i32 = b.trim().parse().unwrap_or(0);
    std::thread::sleep(Duration::from_millis(200));
    assert_ne!(pid, 0, "no child pid: {b:?}");
    assert!(gone(pid), "the child {pid} survived the cancel");
    sandbox::set_kill_grace(Duration::from_secs(3));
}

fn run_cancel_kills_tree() {
    let e = Env::new();
    cancel_kills_tree(sandbox::run, &e);
}

/// `RunUnrestricted`, which has no test of its own in v2: the exit status, the output, the environment, the
/// directory, the setup errors, and the kill of the process group on cancel.
fn run_unrestricted() {
    let e = Env::new();
    let mut pol = Policy {
        argv: vec!["sh".into(), "-c".into(), "echo out; echo err >&2; echo \"$X\"; pwd; exit 3".into()],
        env: vec![format!("PATH={}", tool_dirs().join(":")), "X=from-env".into()],
        dir: s(&e.workspace),
        ..Policy::default()
    };
    let out = Arc::new(Mutex::new(Vec::<u8>::new()));
    let err = Arc::new(Mutex::new(Vec::<u8>::new()));
    let r = sandbox::run_unrestricted(
        &Context::background(),
        &pol,
        Io { stdin: None, stdout: Some(out.clone()), stderr: Some(err.clone()) },
    );
    assert!(matches!(r, Ok(3)), "{r:?}");
    assert_eq!(String::from_utf8_lossy(&out.lock().unwrap()), format!("out\nfrom-env\n{}\n", e.workspace.display()));
    assert_eq!(String::from_utf8_lossy(&err.lock().unwrap()), "err\n");
    // the input reaches the command
    pol.argv = vec!["cat".into()];
    let both = Arc::new(Mutex::new(Vec::<u8>::new()));
    let r = sandbox::run_unrestricted(
        &Context::background(),
        &pol,
        Io { stdin: Some(Box::new(&b"piped"[..])), stdout: Some(both.clone()), stderr: Some(both.clone()) },
    );
    assert!(matches!(r, Ok(0)), "{r:?}");
    assert_eq!(String::from_utf8_lossy(&both.lock().unwrap()), "piped");
    pol.argv = vec!["definitely-not-installed".into()];
    let r = sandbox::run_unrestricted(&Context::background(), &pol, Io::default());
    assert!(
        matches!(&r, Err(RunError::Setup(m)) if m == "definitely-not-installed: command not found in PATH"),
        "{r:?}"
    );
    pol.argv.clear();
    let r = sandbox::run_unrestricted(&Context::background(), &pol, Io::default());
    assert!(matches!(&r, Err(RunError::Setup(m)) if m == "policy has no command"), "{r:?}");
    cancel_kills_tree(sandbox::run_unrestricted, &e);
}

/// A process that the command leaves in the background with its output open does not hold up the end of the run:
/// it is killed with the process group when the command exits, and the output ends there.
fn background_keeps_output_open() {
    let e = Env::new();
    let pidfile = e.workspace.join("background.pid");
    for (name, run) in [
        ("run", sandbox::run as fn(&Context, &Policy, Io) -> Result<i32, RunError>),
        ("run_unrestricted", sandbox::run_unrestricted),
    ] {
        let _ = std::fs::remove_file(&pidfile);
        let mut pol = default_policy(&Options {
            workspace: s(&e.workspace),
            home: s(&e.home),
            temp: s(&e.tmp),
            path_dirs: tool_dirs(),
            net: Net::Open,
            ..Options::default()
        });
        pol.env = vec![format!("PATH={}", tool_dirs().join(":"))];
        pol.dir = s(&e.workspace);
        pol.argv = vec!["sh".into(), "-c".into(), format!("sleep 60 & echo $! > {}; echo done", pidfile.display())];
        let out = Arc::new(Mutex::new(Vec::<u8>::new()));
        // a deadline, so that a regression fails instead of hanging the suite
        let ctx = Context::background().with_timeout(Duration::from_secs(30));
        let start = Instant::now();
        let r = run(&ctx, &pol, Io { stdin: None, stdout: Some(out.clone()), stderr: Some(out.clone()) });
        assert!(matches!(r, Ok(0)), "{name}: {r:?}");
        assert!(start.elapsed() < Duration::from_secs(10), "{name}: the run took {:?}", start.elapsed());
        assert_eq!(String::from_utf8_lossy(&out.lock().unwrap()), "done\n", "{name}");
        let mut b = String::new();
        std::fs::File::open(&pidfile).and_then(|mut f| f.read_to_string(&mut b)).unwrap_or_default();
        let pid: i32 = b.trim().parse().unwrap_or(0);
        std::thread::sleep(Duration::from_millis(200));
        assert_ne!(pid, 0, "{name}: no background pid: {b:?}");
        assert!(gone(pid), "{name}: the background process {pid} survived");
    }
}
