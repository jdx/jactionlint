//! The tests of process_test.go.

use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::mpsc;
use std::time::Duration;

use super::*;

fn command(p: &Arc<ConcurrentProcess>, cmd: &str) -> Option<ExternalCommand> {
    match p.new_command_runner(cmd, false) {
        Ok(c) => Some(c),
        Err(e) => {
            eprintln!("{cmd} command is necessary to run this test: {e}");
            None
        }
    }
}

/// `testStartEchoCommand`: starts `echo` and returns the flag it sets when it is done.
fn start_echo(p: &Arc<ConcurrentProcess>) -> Option<Arc<AtomicBool>> {
    let echo = command(p, "echo")?;
    let done = Arc::new(AtomicBool::new(false));
    let d = done.clone();
    echo.run(&[], String::new(), move |r| {
        r?;
        d.store(true, Ordering::SeqCst);
        Ok(())
    });
    Some(done)
}

fn strs(v: &[&str]) -> Vec<String> {
    v.iter().map(|s| s.to_string()).collect()
}

#[cfg(unix)]
#[test]
fn run_concurrently() {
    let p = Arc::new(ConcurrentProcess::new(5));
    let Some(sleep) = command(&p, "sleep") else { return };
    let start = std::time::Instant::now();
    for _ in 0..5 {
        sleep.run(&strs(&["0.1"]), String::new(), |r| r.map(|_| ()));
    }
    sleep.wait().unwrap();
    p.wait();
    let sec = start.elapsed().as_secs_f64();
    assert!(sec < 0.5, "commands did not run concurrently. running five `sleep 0.1` commands took {sec} seconds");
}

#[test]
fn run_with_args() {
    let p = Arc::new(ConcurrentProcess::new(1));
    if look_path("echo").is_err() {
        return;
    }
    let echo = p.new_command_runner("echo hello", false).expect("parsing \"echo hello\"");
    let done = Arc::new(AtomicBool::new(false));
    let d = done.clone();
    echo.run(&[], String::new(), move |r| {
        assert_eq!(r?, b"hello\n");
        d.store(true, Ordering::SeqCst);
        Ok(())
    });
    p.wait();
    assert!(done.load(Ordering::SeqCst), "callback did not run");
}

#[test]
fn run_multiple_commands_concurrently() {
    let p = Arc::new(ConcurrentProcess::new(3));
    let done: Vec<Arc<AtomicBool>> = (0..5).map(|_| Arc::new(AtomicBool::new(false))).collect();
    let mut cmds = Vec::new();
    for d in &done {
        let Some(echo) = command(&p, "echo") else { return };
        let d = d.clone();
        echo.run(&strs(&["hello"]), String::new(), move |r| {
            r?;
            d.store(true, Ordering::SeqCst);
            Ok(())
        });
        cmds.push(echo);
    }
    for (i, c) in cmds.iter().enumerate() {
        c.wait().unwrap_or_else(|e| panic!("cmds[{i}] failed: {e}"));
    }
    for (i, d) in done.iter().enumerate() {
        assert!(d.load(Ordering::SeqCst), "cmds[{i}] did not finish");
    }
}

#[test]
fn wait_multiple_commands_finish() {
    let p = Arc::new(ConcurrentProcess::new(2));
    let done: Vec<Arc<AtomicBool>> = (0..3).map(|_| Arc::new(AtomicBool::new(false))).collect();
    for d in &done {
        let Some(echo) = command(&p, "echo") else { return };
        let d = d.clone();
        echo.run(&strs(&["hello"]), String::new(), move |r| {
            r?;
            d.store(true, Ordering::SeqCst);
            Ok(())
        });
    }
    p.wait();
    for (i, d) in done.iter().enumerate() {
        assert!(d.load(Ordering::SeqCst), "cmds[{i}] did not finish");
    }
}

#[test]
fn input_stdin() {
    let p = Arc::new(ConcurrentProcess::new(1));
    let Some(cat) = command(&p, "cat") else { return };
    let out = Arc::new(Mutex::new(Vec::new()));
    let o = out.clone();
    cat.run(&[], "this is test".to_string(), move |r| {
        *o.lock().unwrap() = r?;
        Ok(())
    });
    cat.wait().unwrap();
    p.wait();
    assert_eq!(*out.lock().unwrap(), b"this is test", "stdin was not input to `cat` command");
}

/// Issue #650: concurrent runs with a payload larger than the buffer of a pipe must not deadlock.
#[test]
fn concurrent_stdin_does_not_deadlock() {
    let p = Arc::new(ConcurrentProcess::new(5));
    let payload = "x".repeat(64 * 1024);
    let (tx, rx) = mpsc::channel();
    let p2 = p.clone();
    std::thread::spawn(move || {
        let mut cmds = Vec::new();
        for _ in 0..5 {
            let Some(cat) = command(&p2, "cat") else { break };
            let n = payload.len();
            cat.run(&[], payload.clone(), move |r| {
                assert_eq!(r?.len(), n);
                Ok(())
            });
            cmds.push(cat);
        }
        for c in &cmds {
            c.wait().unwrap();
        }
        p2.wait();
        tx.send(()).unwrap();
    });
    rx.recv_timeout(Duration::from_secs(10)).expect("concurrent stdin writes deadlocked, see issue #650");
}

#[test]
fn error_command_not_found() {
    let p = Arc::new(ConcurrentProcess::new(1));
    let c = ExternalCommand::unresolved(p.clone(), "this-command-does-not-exist", false);
    c.run(&[], String::new(), |r| match r {
        Err(e) => Err(format!("yay! error found! {e}")),
        Ok(_) => panic!("command not found error did not occur"),
    });
    let Some(echo_done) = start_echo(&p) else { return };
    let err = c.wait().unwrap_err();
    assert!(err.contains("yay! error found!"), "error was not reported by wait(): {err}");
    assert!(err.contains("exec: \"this-command-does-not-exist\": executable file not found in $PATH"), "{err}");
    p.wait();
    assert!(echo_done.load(Ordering::SeqCst), "a command following the error did not run");
}

#[test]
fn error_in_callback() {
    let p = Arc::new(ConcurrentProcess::new(1));
    let Some(echo) = command(&p, "echo") else { return };
    echo.run(&[], String::new(), |r| {
        r?;
        Err("dummy error".to_string())
    });
    let Some(echo_done) = start_echo(&p) else { return };
    assert_eq!(echo.wait(), Err("dummy error".to_string()));
    p.wait();
    assert!(echo_done.load(Ordering::SeqCst), "a command following the error did not run");
}

#[cfg(unix)]
#[test]
fn error_linter_failed() {
    let p = Arc::new(ConcurrentProcess::new(1));
    let Some(ls) = command(&p, "ls") else { return };
    // ls of a directory which does not exist fails like an external linter which prints nothing
    ls.run(&strs(&["oops-this-directory-does-not-exist"]), String::new(), |r| {
        r?;
        panic!("error did not occur on running the process");
    });
    let Some(echo_done) = start_echo(&p) else { return };
    let msg = ls.wait().unwrap_err();
    assert!(
        msg.contains("but stdout was empty") && msg.contains("oops-this-directory-does-not-exist"),
        "Error message was unexpected: {msg:?}"
    );
    p.wait();
    assert!(echo_done.load(Ordering::SeqCst), "a command following the error did not run");
}

#[test]
fn run_concurrently_and_wait() {
    let p = Arc::new(ConcurrentProcess::new(2));
    let Some(echo) = command(&p, "echo") else { return };
    let echo = Arc::new(echo);
    let threads: Vec<_> = (0..3)
        .map(|_| {
            let e = echo.clone();
            std::thread::spawn(move || {
                for _ in 0..5 {
                    e.run(&[], String::new(), |r| r.map(|_| ()));
                }
            })
        })
        .collect();
    for t in threads {
        t.join().unwrap();
    }
    p.wait();
}

#[cfg(unix)]
#[test]
fn combine_stdout_and_stderr() {
    let p = Arc::new(ConcurrentProcess::new(1));
    let Some(mut bash) = command(&p, "bash") else { return };
    bash.combine_output = true;
    let (tx, rx) = mpsc::channel();
    bash.run(&strs(&["-c", "echo 'hello stdout'; echo 'hello stderr' >&2"]), String::new(), move |r| {
        tx.send(String::from_utf8(r?).unwrap()).unwrap();
        Ok(())
    });
    let out = rx.recv().unwrap();
    bash.wait().unwrap();
    p.wait();
    assert!(out.contains("hello stdout"), "stdout was not captured: {out:?}");
    assert!(out.contains("hello stderr"), "stderr was not captured: {out:?}");
}

#[cfg(unix)]
#[test]
fn command_exit_status_non_zero() {
    let p = Arc::new(ConcurrentProcess::new(1));
    let Some(f) = command(&p, "false") else { return };
    let (tx, rx) = mpsc::channel();
    f.run(&[], String::new(), move |r| {
        tx.send(r).unwrap();
        Ok(())
    });
    let r = rx.recv().unwrap();
    f.wait().unwrap();
    p.wait();
    let msg = r.unwrap_err();
    assert!(msg.contains("exited with status 1"), "Unexpected error happened: {msg:?}");
}

#[test]
fn commandline_parse_error() {
    let p = Arc::new(ConcurrentProcess::new(1));
    for (what, cmd) in [
        ("broken command line", "'broken' 'arg"),
        ("executable file not found", "this-command-does-not-exist"),
        ("empty", ""),
    ] {
        assert!(p.new_command_runner(cmd, true).is_err(), "{what}: command {cmd:?} caused no error");
    }
}

#[cfg(unix)]
#[test]
fn look_path_errors_are_the_ones_of_go() {
    assert_eq!(
        look_path("/nonexistent/dir/shellcheck"),
        Err("exec: \"/nonexistent/dir/shellcheck\": stat /nonexistent/dir/shellcheck: no such file or directory"
            .to_string())
    );
    assert_eq!(look_path("/"), Err("exec: \"/\": is a directory".to_string()));
    assert_eq!(
        look_path("this-command-does-not-exist"),
        Err("exec: \"this-command-does-not-exist\": executable file not found in $PATH".to_string())
    );
    // A command line: the error is the one of the whole value
    assert_eq!(
        resolve_external_command("this-command-does-not-exist --flag"),
        Err("exec: \"this-command-does-not-exist --flag\": executable file not found in $PATH".to_string())
    );
    if let Ok(sh) = look_path("sh") {
        assert_eq!(resolve_external_command("sh -e"), Ok((sh, vec!["-e".to_string()])));
    }
}

#[cfg(unix)]
#[test]
fn look_path_refuses_relative_path_entries() {
    use std::os::unix::fs::PermissionsExt;
    let d = std::env::temp_dir().join(format!("jactionlint-lookpath-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&d);
    std::fs::create_dir_all(&d).unwrap();
    let exe = d.join("tool");
    std::fs::write(&exe, "#!/bin/sh\n").unwrap();
    std::fs::set_permissions(&exe, std::fs::Permissions::from_mode(0o755)).unwrap();
    let abs = d.to_string_lossy().into_owned();
    let cwd = std::env::current_dir().unwrap().to_string_lossy().into_owned();
    let rel = gopath::rel(&cwd, &abs).unwrap();
    assert_eq!(look_path_unix("tool", &abs), Ok(gopath::join(&[&abs, "tool"])));
    // execabs: a name found through a relative directory of PATH is not run, with v2's text
    let want = format!("tool resolves to executable in current directory (./{})", gopath::join(&[&rel, "tool"]));
    assert_eq!(look_path_unix("tool", &format!("{rel}:{abs}")), Err(want));
    std::fs::remove_dir_all(&d).unwrap();
}

/// The stderr saved of `b` when it is written in chunks of `chunk` bytes.
fn saved(b: &[u8], chunk: usize) -> Vec<u8> {
    let mut s = StderrSaver::default();
    for c in b.chunks(chunk) {
        s.write(c);
    }
    s.bytes()
}

#[test]
fn saved_stderr_keeps_both_ends() {
    const N: usize = 32 * 1024;
    let b: Vec<u8> = (0..70 * 1024).map(|i| (i % 251) as u8).collect();
    let mut want = b[..N].to_vec();
    want.extend_from_slice(format!("\n... omitting {} bytes ...\n", 6 * 1024).as_bytes());
    want.extend_from_slice(&b[b.len() - N..]);
    for chunk in [1, 1000, 8192, N, N + 1, 2 * N + 7, b.len()] {
        assert_eq!(saved(&b, chunk), want, "chunks of {chunk}");
        // up to twice 32 KiB, every byte is kept
        assert_eq!(saved(&b[..2 * N], chunk), &b[..2 * N], "chunks of {chunk}");
        assert_eq!(saved(&b[..N + 5], chunk), &b[..N + 5], "chunks of {chunk}");
    }
    assert_eq!(saved(&[], 1), b"");
}

#[cfg(unix)]
#[test]
fn error_keeps_the_ends_of_stderr() {
    let p = Arc::new(ConcurrentProcess::new(1));
    let Some(sh) = command(&p, "sh") else { return };
    let (tx, rx) = mpsc::channel();
    let script = "printf start >&2; head -c 1000000 /dev/zero | tr '\\0' x >&2; printf end >&2; exit 3";
    sh.run(&strs(&["-c", script]), String::new(), move |r| {
        tx.send(r).unwrap();
        Ok(())
    });
    let r = rx.recv().unwrap();
    sh.wait().unwrap();
    p.wait();
    let msg = r.unwrap_err();
    assert!(msg.contains("exited with status 3 but stdout was empty"), "{msg:?}");
    assert!(msg.contains("stderr: \"startxxx") && msg.ends_with("xxxend\""), "{msg:?}");
    assert!(msg.contains(&format!("... omitting {} bytes ...", 1_000_008 - 64 * 1024)), "{msg:?}");
}
