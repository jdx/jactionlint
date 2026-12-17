//! netproxy_test.go.

use std::io::{BufRead, BufReader, Read, Write};
use std::net::{TcpListener, TcpStream};

use super::*;
use crate::fetch::tests::TestServer;

/// `viaProxy`: a GET through the proxy.
fn via_proxy(p: &Proxy, target: &str) -> reqwest::Result<(u16, String)> {
    let c = reqwest::blocking::Client::builder().proxy(reqwest::Proxy::all(p.url()).unwrap()).build()?;
    let r = c.get(target).send()?;
    let code = r.status().as_u16();
    Ok((code, r.text()?))
}

fn origin() -> (TestServer, String) {
    let srv = TestServer::new(|_| (200, vec![], b"origin says hi".to_vec()));
    let name = srv.url.trim_start_matches("http://").rsplit_once(':').unwrap().0.to_string();
    (srv, name)
}

/// `TestProxyAllowListAndLearn`.
#[test]
fn proxy_allow_list_and_learn() {
    let (origin, name) = origin();

    // not listed: refused with a message that names the flag
    let p = start_proxy::<&str>(&[], false).unwrap();
    let (code, body) = via_proxy(&p, &origin.url).unwrap();
    assert_eq!(code, 403, "an unlisted host answered {code}");
    assert_eq!(
        body,
        format!("jactionlint: {name} is not on the allow-list of --net=proxy (add it with --allow-net {name})\n")
    );
    assert_eq!(p.denied(), std::slice::from_ref(&name));

    // listed by the user: a literal loopback address is allowed because the user named it
    let p2 = start_proxy(&[name.as_str()], false).unwrap();
    assert_eq!(via_proxy(&p2, &origin.url).unwrap(), (200, "origin says hi".to_string()));

    // learn mode refuses nothing but still keeps loopback and private addresses out unless named
    let p3 = start_proxy::<&str>(&[], true).unwrap();
    let (code, _) = via_proxy(&p3, &origin.url).unwrap();
    assert_eq!(code, 502, "a loopback target must be refused even in learn mode");
    assert_eq!(p3.hosts(), std::slice::from_ref(&name));
    // also when a name leads there
    let port = origin.url.rsplit_once(':').unwrap().1;
    let (code, body) = via_proxy(&p3, &format!("http://localhost:{port}/")).unwrap();
    assert_eq!(code, 502, "{body}");
    assert!(body.contains("is an address of this machine or of a private network"), "{body}");
    let p4 = start_proxy(&["LOCALHOST"], false).unwrap();
    assert_eq!(via_proxy(&p4, &format!("http://localhost:{port}/")).unwrap().0, 200);

    // not an absolute URL
    let mut c = TcpStream::connect(p.url().trim_start_matches("http://")).unwrap();
    c.write_all(b"GET /x HTTP/1.1\r\nHost: a\r\n\r\n").unwrap();
    let mut status = String::new();
    BufReader::new(&c).read_line(&mut status).unwrap();
    assert!(status.starts_with("HTTP/1.1 400 "), "{status}");
}

/// Request bodies, in both framings, and several requests on one connection.
#[test]
fn proxy_forwards_bodies() {
    let origin = TestServer::new(|r| {
        let te = r.headers.get("transfer-encoding").cloned().unwrap_or_default();
        (200, vec![("X-Path".into(), r.path.clone())], format!("te={te}").into_bytes())
    });
    let name = origin.url.trim_start_matches("http://").rsplit_once(':').unwrap().0.to_string();
    let p = start_proxy(&[name.as_str()], false).unwrap();
    let c = reqwest::blocking::Client::builder().proxy(reqwest::Proxy::all(p.url()).unwrap()).build().unwrap();
    for i in 0..3 {
        let r = c.post(format!("{}/post/{i}", origin.url)).body(vec![b'x'; 100_000]).send().unwrap();
        assert_eq!(r.status(), 200);
        assert_eq!(r.headers().get("x-path").unwrap(), &format!("/post/{i}"));
        r.text().unwrap();
    }
    let body = reqwest::blocking::Body::new(std::io::Cursor::new(vec![b'y'; 70_000]));
    let r = c.put(format!("{}/chunked", origin.url)).body(body).send().unwrap();
    assert_eq!(r.status(), 200);
    assert_eq!(r.text().unwrap(), "te=chunked");
    let r = c.head(format!("{}/head", origin.url)).send().unwrap();
    assert_eq!(r.status(), 200);
}

/// `TestProxyConnect`.
#[test]
fn proxy_connect() {
    let ln = TcpListener::bind("127.0.0.1:0").unwrap();
    let target = ln.local_addr().unwrap().to_string();
    std::thread::spawn(move || {
        for c in ln.incoming() {
            let Ok(mut c) = c else { return };
            std::thread::spawn(move || {
                let _ = c.write_all(b"tunnel-open\n");
            });
        }
    });
    let name = target.rsplit_once(':').unwrap().0.to_string();
    for (allow, want) in [(vec![], "403"), (vec![name.clone()], "200")] {
        let p = start_proxy(&allow, false).unwrap();
        let mut c = TcpStream::connect(p.url().trim_start_matches("http://")).unwrap();
        write!(c, "CONNECT {target} HTTP/1.1\r\nHost: {target}\r\n\r\n").unwrap();
        let mut br = BufReader::new(c.try_clone().unwrap());
        let mut status = String::new();
        br.read_line(&mut status).unwrap();
        assert!(status.contains(want), "allow {allow:?}: {status:?}, want {want}");
        if want == "200" {
            loop {
                let mut l = String::new();
                br.read_line(&mut l).unwrap();
                if l == "\r\n" || l.is_empty() {
                    break;
                }
            }
            let mut l = String::new();
            br.read_line(&mut l).unwrap();
            assert_eq!(l, "tunnel-open\n", "through the tunnel");
            let mut rest = Vec::new();
            br.read_to_end(&mut rest).unwrap();
            assert!(rest.is_empty());
        }
        p.close();
    }
    // a target without a port
    let p = start_proxy::<&str>(&[], false).unwrap();
    let mut c = TcpStream::connect(p.url().trim_start_matches("http://")).unwrap();
    c.write_all(b"CONNECT example.com HTTP/1.1\r\nHost: example.com\r\n\r\n").unwrap();
    let mut status = String::new();
    BufReader::new(&c).read_line(&mut status).unwrap();
    assert!(status.starts_with("HTTP/1.1 400 "), "{status}");
}

/// `TestHostMatches`.
#[test]
fn host_matching() {
    for (pat, host, want) in [
        ("github.com", "github.com", true),
        ("github.com", "api.github.com", false),
        ("*.github.com", "api.github.com", true),
        ("*.github.com", "github.com", false),
        ("*.github.com", "evilgithub.com", false),
        ("*.githubusercontent.com", "objects.githubusercontent.com", true),
    ] {
        assert_eq!(host_matches(pat, host), want, "host_matches({pat:?}, {host:?})");
    }
    let p = start_proxy::<&str>(&[], false).unwrap();
    for (host, want) in
        [("registry.npmjs.org", true), ("Crates.IO", true), ("evil.example", false), ("github.com.evil.example", false)]
    {
        assert_eq!(p.allowed(host), want, "allowed({host:?})");
    }
}

#[test]
fn addresses_refused() {
    for (ip, want) in [
        ("127.0.0.1", true),
        ("10.1.2.3", true),
        ("172.16.0.1", true),
        ("172.32.0.1", false),
        ("192.168.1.1", true),
        ("169.254.169.254", true),
        ("224.0.0.1", true),
        ("0.0.0.0", true),
        ("8.8.8.8", false),
        ("::1", true),
        ("::", true),
        ("fd00::1", true),
        ("fe80::1", true),
        ("ff02::1", true),
        ("::ffff:127.0.0.1", true),
        ("2606:4700::1111", false),
    ] {
        assert_eq!(refused_ip(ip.parse().unwrap()), want, "{ip}");
    }
    assert_eq!(split_host_port("[::1]:443").unwrap(), ("::1".to_string(), "443".to_string()));
    assert_eq!(split_host_port("a:1").unwrap(), ("a".to_string(), "1".to_string()));
    assert!(split_host_port("a").is_err());
    assert!(split_host_port("a:b:c").is_err());
}

#[test]
fn env_and_close() {
    let p = start_proxy::<&str>(&[], false).unwrap();
    let env = p.env();
    assert_eq!(env["HTTPS_PROXY"], p.url());
    assert_eq!(env["no_proxy"], "127.0.0.1,localhost,::1");
    assert_eq!(env["NODE_USE_ENV_PROXY"], "1");
    assert_eq!(env.len(), 9);
    // an idle connection is closed, and the port is no longer served
    let mut idle = TcpStream::connect(p.url().trim_start_matches("http://")).unwrap();
    std::thread::sleep(Duration::from_millis(50));
    let start = Instant::now();
    p.close();
    assert!(start.elapsed() < Duration::from_millis(900), "close waited for an idle connection");
    let mut b = [0u8; 1];
    assert_eq!(idle.read(&mut b).unwrap_or(0), 0);
    p.close();
}
