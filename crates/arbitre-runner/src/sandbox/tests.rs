//! The tests of policy_test.go, and the seccomp tests of escape_linux_test.go that do not run a command.

use std::collections::BTreeMap;

use super::seatbelt::seatbelt_profile;
use super::*;

fn ok_policy() -> Policy {
    Policy {
        version: POLICY_VERSION,
        net: Net::Open,
        argv: vec!["/bin/true".into()],
        exec: vec!["/usr".into()],
        ..Policy::default()
    }
}

#[test]
fn policy_validate() {
    ok_policy().validate().unwrap();
    type Mod = (&'static str, fn(&mut Policy));
    let mods: [Mod; 8] = [
        ("version", |p| p.version = 2),
        ("no command", |p| p.argv.clear()),
        ("empty command", |p| p.argv = vec![String::new()]),
        ("relative exec", |p| p.exec = vec!["usr".into()]),
        ("relative write", |p| p.write = vec!["./x".into()]),
        ("relative dir", |p| p.dir = "x".into()),
        ("nul", |p| p.read = vec!["/a\0b".into()]),
        ("ports without proxy", |p| p.connect_ports = vec![80]),
    ];
    for (name, m) in mods {
        let mut p = ok_policy();
        m(&mut p);
        assert!(p.validate().is_err(), "{name}: want an error");
    }
    // an unknown network mode can only come from the serialized form
    let err = parse_policy(br#"{"version":1,"net":"wide","argv":["x"]}"#).unwrap_err();
    assert_eq!(err, r#"unknown network mode "wide""#);
}

#[test]
fn policy_round_trip() {
    let mut p = Policy {
        net: Net::Proxy,
        connect_ports: vec![8080, 9000],
        argv: vec!["sh".into(), "-c".into(), "true".into()],
        env: vec!["A=1".into()],
        dir: "/work".into(),
        exec: vec!["/usr".into()],
        read: vec!["/etc".into()],
        write: vec!["/work".into()],
        ..Policy::default()
    };
    let b = p.marshal();
    assert_eq!(
        String::from_utf8_lossy(&b),
        r#"{"version":1,"exec":["/usr"],"read":["/etc"],"write":["/work"],"net":"proxy","connect_ports":[8080,9000],"argv":["sh","-c","true"],"env":["A=1"],"dir":"/work"}"#,
        "the JSON of json.Marshal"
    );
    let got = parse_policy(&b).unwrap();
    assert_eq!(got, p);
    for bad in [
        "",
        "{",
        r#"{"version":1,"net":"open","argv":["x"]} {}"#,
        r#"{"version":1,"net":"open","argv":["x"],"surprise":1}"#,
        "[]",
        "null",
    ] {
        assert!(parse_policy(bad.as_bytes()).is_err(), "ParsePolicy({bad:?}) must fail");
    }
    // what parses validates and serializes again (the seeds of FuzzParsePolicy)
    for seed in [
        r#"{"version":1,"net":"open","argv":["/bin/true"],"exec":["/usr"]}"#,
        r#"{"version":1,"net":"proxy","connect_ports":[1],"argv":["x"]}"#,
        r#"{"version":1,"net":"none","argv":["x"],"write":["/a","/b"],"env":["A=B"]}"#,
    ] {
        let mut p = parse_policy(seed.as_bytes()).unwrap();
        p.validate().unwrap();
        assert_eq!(parse_policy(&p.marshal()).unwrap(), p);
    }
}

#[test]
fn scrub() {
    let parent = [
        "PATH=/usr/bin",
        "HOME=/home/me",
        "AWS_SECRET_ACCESS_KEY=x",
        "GITHUB_TOKEN=y",
        "LANG=C",
        "SSH_AUTH_SOCK=/tmp/a",
    ];
    let extra: BTreeMap<String, String> =
        [("HOME", "/fake"), ("CI", "true")].into_iter().map(|(k, v)| (k.into(), v.into())).collect();
    let got = scrub_env(&parent, DEFAULT_PASS_ENV, &extra);
    assert_eq!(got.join(","), "CI=true,HOME=/fake,LANG=C,PATH=/usr/bin");
    let mut pass = vec!["GITHUB_TOKEN"];
    pass.extend(DEFAULT_PASS_ENV);
    assert!(scrub_env(&parent, &pass, &BTreeMap::new()).contains(&"GITHUB_TOKEN=y".to_string()), "--pass-env lost");
}

#[test]
fn dangerous_env() {
    for n in
        ["NODE_OPTIONS", "ld_preload", "LD_LIBRARY_PATH", "DYLD_INSERT_LIBRARIES", "BASH_ENV", "ENV", "LD_ANYTHING"]
    {
        assert!(is_dangerous_env(n), "{n} must be dangerous");
    }
    for n in ["PATH", "FOO", "GITHUB_SHA", "NODE_ENV"] {
        assert!(!is_dangerous_env(n), "{n} must be allowed");
    }
}

/// The policy of the sandboxes of Linux and macOS, with Unix paths and a `:`-separated PATH (policy_test.go builds on
/// every system but Windows).
#[cfg(unix)]
#[test]
fn default_policy_of_a_step() {
    let p = default_policy(&Options {
        workspace: "/run/work".into(),
        home: "/run/home".into(),
        temp: "/run/tmp".into(),
        tool_cache: "/cache/tools".into(),
        path_dirs: path_dirs("/usr/bin:relative:/opt/x/bin::/usr/local/bin"),
        real_home: "/home/me".into(),
        net: Net::None,
        extra_read: vec!["/data".into()],
        extra_write: vec!["/out".into()],
        ..Options::default()
    });
    for w in ["/run/work", "/run/home", "/run/tmp", "/cache/tools", "/out"] {
        assert!(p.write.iter().any(|s| s == w), "{w} must be writable");
    }
    for e in ["/opt/x/bin", "/usr/local/bin", "/data", "/home/me/.local/share/mise/installs"] {
        assert!(p.exec.iter().any(|s| s == e), "{e} must be executable");
    }
    for list in [&p.exec, &p.read, &p.write] {
        for s in list {
            assert!(
                !matches!(s.as_str(), "/home/me" | "/home/me/.ssh" | "/" | ""),
                "the policy must never allow {s:?}"
            );
            assert!(!s.contains("relative"), "relative PATH entry leaked: {s:?}");
        }
    }
    let check = Policy { argv: vec!["/bin/true".into()], ..p.clone() };
    check.validate().unwrap();
}

#[test]
fn seatbelt() {
    let mut p = Policy {
        version: 1,
        net: Net::Proxy,
        connect_ports: vec![4000, 4001],
        argv: vec!["x".into()],
        exec: vec!["/usr".into()],
        read: vec!["/private/etc".into()],
        write: vec!["/work dir".into(), r#"/we"ird"#.into()],
        ..Policy::default()
    };
    let s = seatbelt_profile(&p);
    for want in [
        "(allow default)",
        "(deny file-write*)",
        r#"(allow file-write* (subpath "/we\"ird") (subpath "/work dir"))"#,
        r#"(deny file-read-data (subpath "/Users")"#,
        r#"(allow file-read-data (subpath "/private/etc") (subpath "/usr") (subpath "/we\"ird") (subpath "/work dir"))"#,
        "(deny network-outbound (remote unix-socket",
        "(deny network-outbound (remote ip))",
        r#"(allow network-outbound (remote ip "localhost:4000"))"#,
        r#"(allow network-outbound (remote ip "localhost:4001"))"#,
    ] {
        assert!(s.contains(want), "profile lacks {want}\n{s}");
    }
    // every ancestor of an allowed directory may be "created", so that mkdir -p finds them existing instead of denied
    for want in
        [r#"(allow file-write-create (literal "/work dir"))"#, r#"(allow file-write-create (literal "/we\"ird"))"#]
    {
        assert!(s.contains(want), "profile lacks {want}");
    }
    let p2 = Policy {
        version: 1,
        net: Net::Open,
        argv: vec!["x".into()],
        write: vec!["/a/b/c".into()],
        ..Policy::default()
    };
    for want in [r#"(literal "/a/b/c")"#, r#"(literal "/a/b")"#, r#"(literal "/a")"#] {
        assert!(seatbelt_profile(&p2).contains(want), "ancestor {want} is missing");
    }
    // the last rule that matches wins, so each allow comes after the deny it opens up
    let at = |needle: &str| s.find(needle).unwrap();
    assert!(at("(deny file-write*)") < at("(allow file-write* (subpath"));
    // a granted directory itself cannot be removed or renamed, only what is beneath it (as with Landlock)
    let roots = r#"(deny file-write-unlink (literal "/we\"ird") (literal "/work dir"))"#;
    assert!(s.contains(roots), "profile lacks {roots}\n{s}");
    assert!(at("(allow file-write* (subpath") < at(roots));
    assert!(at("(deny file-read-data (subpath \"/Users\")") < at("(allow file-read-data (subpath"));
    assert!(at("(deny network-outbound (remote ip))") < at("(allow network-outbound (remote ip"));
    p.net = Net::Open;
    assert!(!seatbelt_profile(&p).contains("(deny network-outbound (remote ip))"), "open mode restricts the network");
    p.net = Net::None;
    let s = seatbelt_profile(&p);
    assert!(s.contains("(deny network-outbound (remote ip))") && !s.contains("localhost:"), "none mode\n{s}");
}

#[test]
fn clean() {
    for (input, want) in [
        ("", "."),
        ("/", "/"),
        ("/a//b/./c/..", "/a/b"),
        ("a/../..", ".."),
        ("/../x", "/x"),
        ("./", "."),
        ("a/b/", "a/b"),
    ] {
        assert_eq!(go_clean(input), want, "Clean({input:?})");
    }
}

#[cfg(all(target_os = "linux", any(target_arch = "x86_64", target_arch = "aarch64")))]
mod seccomp {
    use super::super::linux::seccomp::*;
    use super::Net;

    #[test]
    fn program_shape() {
        for n in [Net::Open, Net::None, Net::Proxy] {
            let prog = build_seccomp(n).unwrap();
            assert!((20..=200).contains(&prog.len()), "{n}: odd program length {}", prog.len());
            // every jump stays inside the program
            for (i, ins) in prog.iter().enumerate() {
                if ins.code & 0x07 == 0x05 && ins.code != 0x05 {
                    assert!(
                        i + 1 + (ins.jt as usize) < prog.len() && i + 1 + (ins.jf as usize) < prog.len(),
                        "{n}: instruction {i} jumps outside"
                    );
                }
            }
            assert_eq!(prog.last().unwrap().code, BPF_RET | BPF_K, "{n}: program does not end with a return");
        }
    }

    /// `bpfRun`: interprets the program for a system call like the kernel does and returns the action.
    fn bpf_run(prog: &[SockFilter], arch: u32, nr: u32, args: &[u32]) -> u32 {
        // struct seccomp_data as 32 bit words: nr, arch, ip(2), args[6](2 each)
        let mut data = [0u32; 16];
        data[0] = nr;
        data[1] = arch;
        for (i, a) in args.iter().enumerate() {
            data[4 + 2 * i] = *a;
        }
        let mut acc = 0u32;
        let mut pc = 0;
        while pc < prog.len() {
            let ins = prog[pc];
            match ins.code {
                c if c == BPF_LD | BPF_W | BPF_ABS => acc = data[(ins.k / 4) as usize],
                c if c == BPF_ALU | BPF_AND | BPF_K => acc &= ins.k,
                c if c == BPF_JMP | BPF_JEQ | BPF_K => pc += usize::from(if acc == ins.k { ins.jt } else { ins.jf }),
                c if c == BPF_JMP | BPF_JSET | BPF_K => {
                    pc += usize::from(if acc & ins.k != 0 { ins.jt } else { ins.jf })
                }
                c if c == BPF_RET | BPF_K => return ins.k,
                c => panic!("unsupported instruction {c:#x} at {pc}"),
            }
            pc += 1;
        }
        panic!("program fell off the end");
    }

    /// The filter itself: every denied call gets EPERM, ordinary calls pass, and the socket rules follow the
    /// network mode.
    #[test]
    fn program_decisions() {
        let eperm = SECCOMP_RET_ERRNO | libc::EPERM as u32;
        let eacces = SECCOMP_RET_ERRNO | libc::EACCES as u32;
        for mode in [Net::Open, Net::None, Net::Proxy] {
            let prog = build_seccomp(mode).unwrap();
            for &nr in DENIED_SYSCALLS {
                assert_eq!(bpf_run(&prog, AUDIT_ARCH, nr as u32, &[]), eperm, "{mode}: syscall {nr}");
            }
            for nr in [
                libc::SYS_read,
                libc::SYS_write,
                libc::SYS_openat,
                libc::SYS_execve,
                libc::SYS_clone,
                libc::SYS_mmap,
                libc::SYS_connect,
                libc::SYS_kill,
                libc::SYS_exit_group,
            ] {
                assert_eq!(bpf_run(&prog, AUDIT_ARCH, nr as u32, &[]), SECCOMP_RET_ALLOW, "{mode}: syscall {nr}");
            }
            assert_eq!(bpf_run(&prog, AUDIT_ARCH ^ 1, libc::SYS_read as u32, &[]), SECCOMP_RET_KILL, "{mode}: arch");
            if X32_BIT != 0 {
                assert_eq!(bpf_run(&prog, AUDIT_ARCH, X32_BIT | libc::SYS_read as u32, &[]), eperm, "{mode}: x32");
            }
            let sock_proto = |domain: i32, typ: u32, proto: i32| {
                bpf_run(&prog, AUDIT_ARCH, libc::SYS_socket as u32, &[domain as u32, typ, proto as u32])
            };
            let sock = |domain: i32, typ: u32| sock_proto(domain, typ, 0);
            let (stream, dgram, raw, seqpacket, dccp, cloexec) = (1, 2, 3, 5, 6, 0o2000000);
            let by_mode = |open: u32, none: u32, proxy: u32| match mode {
                Net::Open => open,
                Net::None => none,
                Net::Proxy => proxy,
            };
            let allow = SECCOMP_RET_ALLOW;
            let cases = [
                ("unix stream", libc::AF_UNIX, stream, allow),
                ("unix dgram", libc::AF_UNIX, dgram, allow),
                ("netlink", libc::AF_NETLINK, raw, allow),
                ("packet", libc::AF_PACKET, raw, eacces),
                ("inet stream", libc::AF_INET, stream, by_mode(allow, eacces, allow)),
                ("inet6 stream", libc::AF_INET6, stream | cloexec, by_mode(allow, eacces, allow)),
                ("inet dgram", libc::AF_INET, dgram, by_mode(allow, eacces, eacces)),
                ("inet6 dgram", libc::AF_INET6, dgram | cloexec, by_mode(allow, eacces, eacces)),
                ("inet raw", libc::AF_INET, raw, by_mode(allow, eacces, eacces)),
            ];
            for (name, domain, typ, want) in cases {
                assert_eq!(sock(domain, typ), want, "{mode}: socket {name}");
            }
            // In proxy mode only TCP: Landlock leaves the connections of other protocols alone.
            use libc::{IPPROTO_MPTCP, IPPROTO_SCTP};
            let protocols = [
                ("inet tcp", libc::AF_INET, stream, libc::IPPROTO_TCP, by_mode(allow, eacces, allow)),
                ("inet6 tcp", libc::AF_INET6, stream | cloexec, libc::IPPROTO_TCP, by_mode(allow, eacces, allow)),
                ("inet sctp stream", libc::AF_INET, stream, IPPROTO_SCTP, by_mode(allow, eacces, eacces)),
                ("inet6 sctp stream", libc::AF_INET6, stream, IPPROTO_SCTP, by_mode(allow, eacces, eacces)),
                ("inet sctp seqpacket", libc::AF_INET, seqpacket, IPPROTO_SCTP, by_mode(allow, eacces, eacces)),
                ("inet mptcp", libc::AF_INET, stream, IPPROTO_MPTCP, by_mode(allow, eacces, eacces)),
                ("inet udp in a stream", libc::AF_INET, stream, libc::IPPROTO_UDP, by_mode(allow, eacces, eacces)),
                ("inet dccp", libc::AF_INET, dccp, 0, by_mode(allow, eacces, eacces)),
                ("unix sctp number", libc::AF_UNIX, stream, IPPROTO_SCTP, allow),
            ];
            for (name, domain, typ, proto, want) in protocols {
                assert_eq!(sock_proto(domain, typ, proto), want, "{mode}: socket {name}");
            }
        }
    }
}
