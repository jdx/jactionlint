use super::*;
use std::path::Path;
use std::process::{Command, Stdio};

fn gz(data: &[u8]) -> Vec<u8> {
    let mut w = GzWriter::new(Vec::new());
    w.write_all(data).unwrap();
    w.finish().unwrap()
}

fn gunzip(data: &[u8]) -> io::Result<Vec<u8>> {
    let mut out = Vec::new();
    GzReader::new(data)?.read_to_end(&mut out)?;
    Ok(out)
}

/// Text with repeats near and far, so that compressors use literals, lengths and distances of every size.
fn sample(n: usize) -> Vec<u8> {
    let words = ["alpha ", "beta ", "gamma\n", "delta-", "epsilon ", "zeta", "eta ", "theta\t", "{\"k\": 1}"];
    let mut x: u64 = 0x9E37_79B9_7F4A_7C15;
    let mut out = Vec::with_capacity(n);
    while out.len() < n {
        x ^= x << 13;
        x ^= x >> 7;
        x ^= x << 17;
        match x % 7 {
            0 => out.push((x >> 8) as u8),
            1 if out.len() > 40000 => {
                let from = out.len() - 30000 - (x >> 20) as usize % 2000;
                let len = 3 + (x >> 40) as usize % 300;
                for i in 0..len {
                    out.push(out[from + i]);
                }
            }
            _ => out.extend_from_slice(words[(x >> 16) as usize % words.len()].as_bytes()),
        }
    }
    out.truncate(n);
    out
}

/// Runs a command with stdin, or `None` when it is not there.
fn pipe(cmd: &str, args: &[&str], input: &[u8]) -> Option<Vec<u8>> {
    let mut child =
        Command::new(cmd).args(args).stdin(Stdio::piped()).stdout(Stdio::piped()).stderr(Stdio::null()).spawn().ok()?;
    let mut stdin = child.stdin.take().unwrap();
    let input = input.to_vec();
    let t = std::thread::spawn(move || stdin.write_all(&input));
    let out = child.wait_with_output().ok()?;
    t.join().unwrap().ok()?;
    out.status.success().then_some(out.stdout)
}

#[test]
fn crc32_check_value() {
    assert_eq!(crc32_update(0, b"123456789"), 0xCBF4_3926);
    assert_eq!(crc32_update(crc32_update(0, b"1234"), b"56789"), 0xCBF4_3926);
    assert_eq!(crc32_update(0, b""), 0);
}

#[test]
fn gzip_round_trip() {
    for n in [0, 1, 100, STORED_MAX - 1, STORED_MAX, STORED_MAX + 1, 3 * STORED_MAX + 17, 300_000] {
        let data = sample(n);
        assert_eq!(gunzip(&gz(&data)).unwrap(), data, "{n} bytes");
    }
    // written in small pieces
    let data = sample(200_000);
    let mut w = GzWriter::new(Vec::new());
    for c in data.chunks(777) {
        w.write_all(c).unwrap();
    }
    assert_eq!(gunzip(&w.finish().unwrap()).unwrap(), data);
}

/// Reads one byte at a time, so that every refill of the input happens at every place.
struct Slow<'a>(&'a [u8]);

impl Read for Slow<'_> {
    fn read(&mut self, buf: &mut [u8]) -> io::Result<usize> {
        if self.0.is_empty() || buf.is_empty() {
            return Ok(0);
        }
        buf[0] = self.0[0];
        self.0 = &self.0[1..];
        Ok(1)
    }
}

#[test]
fn gzip_of_the_system() {
    let data = sample(1 << 20);
    for level in ["-1", "-6", "-9"] {
        let Some(z) = pipe("gzip", &[level, "-c"], &data) else {
            eprintln!("no gzip: skipped");
            return;
        };
        assert_eq!(gunzip(&z).unwrap(), data, "gzip {level}");
    }
    // small inputs, which gzip writes with the fixed code, and empty ones
    for s in [&b""[..], b"a", b"hello, hello, hello world\n", b"aaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaa"] {
        let z = pipe("gzip", &["-c"], s).unwrap();
        assert_eq!(gunzip(&z).unwrap(), s);
        let mut out = Vec::new();
        GzReader::new(Slow(&z)).unwrap().read_to_end(&mut out).unwrap();
        assert_eq!(out, s);
    }
    // with a file name in the header, read a byte at a time
    let small = sample(70_000);
    let z = pipe("gzip", &["-c", "-9"], &small).unwrap();
    let mut out = Vec::new();
    GzReader::new(Slow(&z)).unwrap().read_to_end(&mut out).unwrap();
    assert_eq!(out, small);
    // the system reads ours
    let ours = gz(&data);
    assert_eq!(pipe("gzip", &["-dc"], &ours).unwrap(), data);
}

#[test]
fn gzip_members_and_header_fields() {
    let mut two = gz(b"first ");
    two.extend(gz(b"second"));
    assert_eq!(gunzip(&two).unwrap(), b"first second");
    // FEXTRA, FNAME, FCOMMENT and FHCRC
    let body = gz(b"payload");
    let mut h = vec![0x1f, 0x8b, 8, FLAG_EXTRA | FLAG_NAME | FLAG_COMMENT | FLAG_HCRC, 0, 0, 0, 0, 0, 3];
    h.extend([3, 0, b'a', b'b', b'c']);
    h.extend(b"name.txt\0");
    h.extend(b"a comment\0");
    let crc = crc32_update(0, &h) as u16;
    h.extend(crc.to_le_bytes());
    h.extend(&body[10..]);
    assert_eq!(gunzip(&h).unwrap(), b"payload");
    let n = h.len();
    h[n - body.len() + 10 - 1] ^= 1;
    assert_eq!(gunzip(&h).unwrap_err().to_string(), "gzip: invalid header");
}

#[test]
fn gzip_errors() {
    let msg = |b: &[u8]| gunzip(b).unwrap_err().to_string();
    assert_eq!(msg(b""), "EOF");
    assert_eq!(msg(b"\x1f\x8b\x08"), "unexpected EOF");
    assert_eq!(msg(b"not gzip at all"), "gzip: invalid header");
    let good = gz(b"some data to check");
    assert_eq!(msg(&good[..good.len() - 3]), "unexpected EOF");
    assert_eq!(msg(&good[..15]), "unexpected EOF");
    let mut bad_crc = good.clone();
    let n = bad_crc.len();
    bad_crc[n - 8] ^= 1;
    assert_eq!(msg(&bad_crc), "gzip: invalid checksum");
    let mut bad_size = good.clone();
    bad_size[n - 1] ^= 1;
    assert_eq!(msg(&bad_size), "gzip: invalid checksum");
    let mut garbage_after = good.clone();
    garbage_after.extend(b"xx");
    assert_eq!(msg(&garbage_after), "unexpected EOF");
    garbage_after.extend(b"xxxxxxxxxx");
    assert_eq!(msg(&garbage_after), "gzip: invalid header");
    // a block of type 3, and a stored block whose length is not checked by its complement
    let mut t3 = good[..10].to_vec();
    t3.push(0b111);
    assert!(msg(&t3).starts_with("flate: corrupt input before offset "), "{}", msg(&t3));
    let mut st = good[..10].to_vec();
    st.extend([1, 5, 0, 0, 0]);
    assert!(msg(&st).starts_with("flate: corrupt input before offset "), "{}", msg(&st));
    // a back reference before the start: fixed block, literal 'a', then length 3 at distance 2
    // bits (LSB first): BFINAL 1, BTYPE 01, literal 'a' = 0x30+0x61 in 8 bits reversed, ...
    let mut w = BitWriter::default();
    w.bits(1, 1);
    w.bits(1, 2);
    w.code(0x30 + b'a' as u32, 8);
    w.code(0b0000001, 7); // length symbol 257: 3
    w.code(1, 5); // distance symbol 1: 2
    w.code(0, 7); // end of block
    let mut far = good[..10].to_vec();
    far.extend(w.finish());
    far.extend([0; 8]);
    assert!(msg(&far).starts_with("flate: corrupt input before offset "), "{}", msg(&far));
    // the reader keeps its error
    let mut r = GzReader::new(&bad_crc[..]).unwrap();
    let mut out = Vec::new();
    assert!(r.read_to_end(&mut out).is_err());
    assert_eq!(r.read(&mut [0; 10]).unwrap_err().to_string(), "gzip: invalid checksum");
}

/// Writes DEFLATE bits by hand.
#[derive(Default)]
struct BitWriter {
    out: Vec<u8>,
    acc: u64,
    n: u32,
}

impl BitWriter {
    fn bits(&mut self, v: u32, n: u32) {
        self.acc |= (v as u64) << self.n;
        self.n += n;
        while self.n >= 8 {
            self.out.push(self.acc as u8);
            self.acc >>= 8;
            self.n -= 8;
        }
    }

    /// A Huffman code, which goes most significant bit first.
    fn code(&mut self, c: u32, n: u32) {
        for i in (0..n).rev() {
            self.bits((c >> i) & 1, 1);
        }
    }

    fn finish(mut self) -> Vec<u8> {
        if self.n > 0 {
            self.out.push(self.acc as u8);
        }
        self.out
    }
}

#[test]
fn deflate_fixed_block_by_hand() {
    // "abcabcabc": literals a b c, then length 6 at distance 3 (an overlapping copy)
    let mut w = BitWriter::default();
    w.bits(1, 1);
    w.bits(1, 2);
    for c in b"abc" {
        w.code(0x30 + *c as u32, 8);
    }
    w.code(0b0000100, 7); // length symbol 260: 6
    w.code(2, 5); // distance symbol 2: 3
    w.code(0, 7);
    let raw = w.finish();
    let mut z = vec![0x1f, 0x8b, 8, 0, 0, 0, 0, 0, 0, 255];
    z.extend(&raw);
    z.extend(crc32_update(0, b"abcabcabc").to_le_bytes());
    z.extend(9u32.to_le_bytes());
    assert_eq!(gunzip(&z).unwrap(), b"abcabcabc");
}

fn entries(archive: &[u8]) -> io::Result<Vec<(Header, Vec<u8>)>> {
    let mut tr = TarReader::new(GzReader::new(archive)?);
    let mut out = Vec::new();
    while let Some(h) = tr.next()? {
        let mut data = Vec::new();
        tr.read_to_end(&mut data)?;
        out.push((h, data));
    }
    Ok(out)
}

fn long_name() -> String {
    format!("{}/{}", "d".repeat(60), "f".repeat(110))
}

#[test]
fn tar_round_trip() {
    let long = long_name();
    let split = format!("{}/{}", "p".repeat(120), "n".repeat(90));
    let mut tw = TarWriter::new(GzWriter::new(Vec::new()));
    let files: Vec<(Header, Vec<u8>)> = vec![
        (
            Header { typeflag: TYPE_DIR, name: "top/".into(), mode: 0o755, mtime: 1_700_000_000, ..Default::default() },
            vec![],
        ),
        (
            Header { typeflag: TYPE_REG, name: "top/a.txt".into(), mode: 0o644, size: 5, ..Default::default() },
            b"hello".to_vec(),
        ),
        (
            Header { typeflag: TYPE_REG, name: "top/run.sh".into(), mode: 0o755, size: 600, ..Default::default() },
            sample(600),
        ),
        (
            Header { typeflag: TYPE_REG, name: long.clone(), mode: 0o600, size: 3, ..Default::default() },
            b"abc".to_vec(),
        ),
        (Header { typeflag: TYPE_REG, name: split.clone(), mode: 0o600, size: 0, ..Default::default() }, vec![]),
        (
            Header { typeflag: TYPE_REG, name: "top/é.txt".into(), mode: 0o644, size: 1, ..Default::default() },
            b"e".to_vec(),
        ),
        (
            Header {
                typeflag: TYPE_SYMLINK,
                name: "top/link".into(),
                linkname: "a.txt".into(),
                // macOS refuses readlink on a link without read permission
                mode: 0o777,
                ..Default::default()
            },
            vec![],
        ),
        (
            Header { typeflag: TYPE_SYMLINK, name: "top/far".into(), linkname: long.clone(), ..Default::default() },
            vec![],
        ),
        (
            Header { typeflag: TYPE_REG, name: "top/big".into(), mode: 0o644, size: 200_000, ..Default::default() },
            sample(200_000),
        ),
    ];
    for (h, data) in &files {
        tw.write_header(h).unwrap();
        tw.write_all(data).unwrap();
    }
    let z = tw.finish().unwrap().finish().unwrap();
    let got = entries(&z).unwrap();
    assert_eq!(got.len(), files.len());
    for ((h, data), (gh, gdata)) in files.iter().zip(&got) {
        assert_eq!((&gh.name, &gh.linkname, gh.typeflag, gh.mode), (&h.name, &h.linkname, h.typeflag, h.mode));
        assert_eq!((gh.size, gh.mtime), (h.size, h.mtime));
        assert_eq!(gdata, data, "{}", h.name);
    }

    // the system's tar reads it
    let dir = tempdir();
    if let Some(listing) = pipe("tar", &["tzf", "-"], &z) {
        let listing = String::from_utf8_lossy(&listing);
        assert!(listing.lines().any(|l| l == long), "{listing}");
        assert!(listing.lines().any(|l| l == split), "{listing}");
        let st = Command::new("tar").arg("xzf").arg("-").current_dir(&dir).stdin(Stdio::piped()).spawn();
        if let Ok(mut child) = st {
            child.stdin.take().unwrap().write_all(&z).unwrap();
            assert!(child.wait().unwrap().success());
            assert_eq!(std::fs::read(dir.join(&long)).unwrap(), b"abc");
            assert_eq!(std::fs::read(dir.join("top/big")).unwrap(), sample(200_000));
            assert_eq!(std::fs::read_link(dir.join("top/link")).unwrap(), Path::new("a.txt"));
        }
    }
    let _ = std::fs::remove_dir_all(&dir);
}

#[test]
fn tar_writer_errors() {
    let mut tw = TarWriter::new(Vec::new());
    tw.write_header(&Header { typeflag: TYPE_REG, name: "a".into(), size: 2, ..Default::default() }).unwrap();
    assert_eq!(tw.write(b"abc").unwrap(), 2);
    assert_eq!(tw.write(b"c").unwrap_err().to_string(), "archive/tar: write too long");
    tw.write_header(&Header { typeflag: TYPE_REG, name: "b".into(), size: 2, ..Default::default() }).unwrap();
    tw.write_all(b"x").unwrap();
    assert_eq!(tw.finish().unwrap_err().to_string(), "archive/tar: missed writing 1 bytes");
}

fn tempdir() -> std::path::PathBuf {
    static N: std::sync::atomic::AtomicUsize = std::sync::atomic::AtomicUsize::new(0);
    let d = std::env::temp_dir().join(format!(
        "arbitre-archive-{}-{}",
        std::process::id(),
        N.fetch_add(1, std::sync::atomic::Ordering::Relaxed)
    ));
    std::fs::create_dir_all(&d).unwrap();
    d
}

/// Archives of the system's tar, in the formats it can write: GNU long names, PAX headers, USTAR prefixes.
#[test]
fn tar_of_the_system() {
    let Ok(v) = Command::new("tar").arg("--version").output() else {
        eprintln!("no tar: skipped");
        return;
    };
    let gnu = String::from_utf8_lossy(&v.stdout).contains("GNU tar");
    let src = tempdir();
    let top = src.join("top");
    let long = long_name();
    std::fs::create_dir_all(top.join(Path::new(&long).parent().unwrap())).unwrap();
    std::fs::write(top.join(&long), b"long").unwrap();
    std::fs::write(top.join("a.txt"), b"hello").unwrap();
    std::fs::write(top.join("big"), sample(300_000)).unwrap();
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        std::fs::write(top.join("run.sh"), b"#!/bin/sh\n").unwrap();
        std::fs::set_permissions(top.join("run.sh"), std::fs::Permissions::from_mode(0o755)).unwrap();
        std::os::unix::fs::symlink("a.txt", top.join("link")).unwrap();
        std::os::unix::fs::symlink(&long, top.join("longlink")).unwrap();
        std::fs::hard_link(top.join("a.txt"), top.join("hard")).unwrap();
    }
    let mut formats: Vec<Vec<&str>> = vec![vec![]];
    if gnu {
        formats.extend([vec!["--format=gnu"], vec!["--format=pax"], vec!["--format=ustar"]]);
    } else {
        formats.extend([vec!["--format", "pax"], vec!["--format", "ustar"]]);
    }
    for f in formats {
        let out = Command::new("tar").arg("czf").arg("-").args(&f).arg("top").current_dir(&src).output().unwrap();
        if !out.status.success() {
            // USTAR cannot hold every name: that format is skipped then
            continue;
        }
        let got = entries(&out.stdout).unwrap_or_else(|e| panic!("{f:?}: {e}"));
        let find = |n: &str| got.iter().find(|(h, _)| h.name == n).unwrap_or_else(|| panic!("{f:?}: no {n}"));
        // bsdtar's USTAR leaves out, with a warning but a success, the names that do not fit
        let long_kept = got.iter().any(|(h, _)| h.name == format!("top/{long}"));
        let ustar = f.contains(&"ustar") || f.contains(&"--format=ustar");
        assert!(long_kept || ustar, "{f:?}: no top/{long}");
        assert_eq!(find("top/").0.typeflag, TYPE_DIR, "{f:?}");
        // a.txt and hard are one file: the tar stores its data with whichever name it meets first (bsdtar walks
        // the directory in the order of the file system), and the other name as a hard link
        let data = |n: &str| got.iter().find(|(h, _)| h.name == n && h.typeflag == TYPE_REG).map(|(_, d)| d.clone());
        assert_eq!(data("top/a.txt").or_else(|| data("top/hard")).as_deref(), Some(&b"hello"[..]), "{f:?}");
        assert_eq!(find("top/big").1, sample(300_000));
        if long_kept {
            assert_eq!(find(&format!("top/{long}")).1, b"long", "{f:?}");
        }
        #[cfg(unix)]
        {
            assert_eq!(find("top/run.sh").0.mode & 0o111, 0o111);
            let l = &find("top/link").0;
            assert_eq!((l.typeflag, l.linkname.as_str()), (TYPE_SYMLINK, "a.txt"));
            if let Some((l, _)) = got.iter().find(|(h, _)| h.name == "top/longlink") {
                assert_eq!(l.linkname, long, "{f:?}");
            } else {
                assert!(ustar, "{f:?}: no top/longlink");
            }
            let hard = got.iter().find(|(h, _)| h.typeflag == TYPE_LINK).expect("a hard link");
            assert!(hard.0.linkname.starts_with("top/"), "{:?}", hard.0);
        }
    }
    let _ = std::fs::remove_dir_all(&src);
}

#[test]
fn tar_errors_and_ends() {
    let mut tw = TarWriter::new(Vec::new());
    tw.write_header(&Header { typeflag: TYPE_REG, name: "a".into(), size: 600, ..Default::default() }).unwrap();
    tw.write_all(&[b'x'; 600]).unwrap();
    let raw = tw.finish().unwrap();
    let read = |b: &[u8]| -> io::Result<Vec<String>> {
        let mut tr = TarReader::new(b);
        let mut names = Vec::new();
        while let Some(h) = tr.next()? {
            let mut d = Vec::new();
            tr.read_to_end(&mut d)?;
            names.push(h.name);
        }
        Ok(names)
    };
    assert_eq!(read(&raw).unwrap(), ["a"]);
    // no zero blocks at the end, or one: still the end
    assert_eq!(read(&raw[..512 * 3]).unwrap(), ["a"]);
    assert_eq!(read(&raw[..512 * 4]).unwrap(), ["a"]);
    assert_eq!(read(b"").unwrap(), Vec::<String>::new());
    // cut in the data, in the padding, in a header
    assert_eq!(read(&raw[..700]).unwrap_err().to_string(), "unexpected EOF");
    assert_eq!(read(&raw[..512 + 600 + 10]).unwrap_err().to_string(), "unexpected EOF");
    assert_eq!(read(&raw[..100]).unwrap_err().to_string(), "unexpected EOF");
    // a wrong checksum
    let mut bad = raw.clone();
    bad[0] = b'b';
    assert_eq!(read(&bad).unwrap_err().to_string(), "archive/tar: invalid tar header");
    // a zero block then a header
    let mut zero_then = vec![0u8; 512];
    zero_then.extend(&raw);
    assert_eq!(read(&zero_then).unwrap_err().to_string(), "archive/tar: invalid tar header");
    // a global PAX header is returned, and its records do not change the next entry
    let mut tw = TarWriter::new(Vec::new());
    let data = pax_record("comment", b"0123456789abcdef");
    tw.write_header(&Header {
        typeflag: TYPE_X_GLOBAL_HEADER,
        name: "pax_global_header".into(),
        size: data.len() as i64,
        ..Default::default()
    })
    .unwrap();
    tw.write_all(&data).unwrap();
    tw.write_header(&Header { typeflag: TYPE_REG_A, name: "old/".into(), ..Default::default() }).unwrap();
    tw.write_header(&Header { typeflag: TYPE_REG_A, name: "old/file".into(), ..Default::default() }).unwrap();
    let raw = tw.finish().unwrap();
    let mut tr = TarReader::new(&raw[..]);
    let g = tr.next().unwrap().unwrap();
    assert_eq!((g.typeflag, g.name.as_str()), (TYPE_X_GLOBAL_HEADER, "pax_global_header"));
    assert_eq!(g.pax_records.get("comment").map(String::as_str), Some("0123456789abcdef"));
    assert_eq!(tr.next().unwrap().unwrap().typeflag, TYPE_DIR);
    assert_eq!(tr.next().unwrap().unwrap().typeflag, TYPE_REG);
    assert!(tr.next().unwrap().is_none());
}

/// Raw `x` or `g` header followed by an entry, as Go's reader sees them: the `path` of a global header names it and
/// applies to nothing else, and an empty record of an extended header keeps the field of the USTAR header.
#[test]
fn tar_pax_records_as_go_applies_them() {
    let special = |tw: &mut TarWriter<Vec<u8>>, typeflag: u8, records: &[(&str, &[u8])]| {
        let data: Vec<u8> = records.iter().flat_map(|(k, v)| pax_record(k, v)).collect();
        let h = Header { typeflag, name: "hdr".into(), size: data.len() as i64, ..Default::default() };
        tw.write_header(&h).unwrap();
        tw.write_all(&data).unwrap();
    };
    let mut tw = TarWriter::new(Vec::new());
    special(&mut tw, TYPE_X_GLOBAL_HEADER, &[("path", b"global"), ("comment", b"c")]);
    tw.write_header(&Header { typeflag: TYPE_REG, name: "a".into(), ..Default::default() }).unwrap();
    special(&mut tw, TYPE_X_HEADER, &[("path", b""), ("mtime", b""), ("uname", b""), ("comment", b"")]);
    let b = Header { typeflag: TYPE_REG, name: "b".into(), mtime: 1234, uname: "u".into(), ..Default::default() };
    tw.write_header(&b).unwrap();
    let raw = tw.finish().unwrap();
    let mut tr = TarReader::new(&raw[..]);
    let g = tr.next().unwrap().unwrap();
    assert_eq!((g.typeflag, g.name.as_str()), (TYPE_X_GLOBAL_HEADER, "global"));
    assert_eq!(g.pax_records.get("path").map(String::as_str), Some("global"));
    assert_eq!(tr.next().unwrap().unwrap().name, "a");
    let got = tr.next().unwrap().unwrap();
    assert_eq!((got.name.as_str(), got.mtime, got.uname.as_str()), ("b", 1234, "u"));
    assert_eq!(got.pax_records.get("comment").map(String::as_str), Some(""));
    assert!(tr.next().unwrap().is_none());
}

#[test]
fn tar_numbers() {
    assert_eq!(parse_numeric(b"0000644\0").unwrap(), 0o644);
    assert_eq!(parse_numeric(b"  644 \0").unwrap(), 0o644);
    assert_eq!(parse_numeric(b"\0\0\0\0").unwrap(), 0);
    assert!(parse_numeric(b"0009\0").is_err());
    let mut b256 = [0u8; 12];
    b256[0] = 0x80;
    b256[11] = 0x10;
    b256[10] = 0x01;
    assert_eq!(parse_numeric(&b256).unwrap(), 0x110);
    let neg = [0xffu8; 8];
    assert_eq!(parse_numeric(&neg).unwrap(), -1);
    assert_eq!(pax_record("path", b"a"), b"9 path=a\n");
    let r = pax_record("k", "v".repeat(95).as_bytes());
    assert_eq!(r.len(), 102);
    assert!(r.starts_with(b"102 "));
    assert_eq!(
        split_ustar_path(format!("{}/{}", "a".repeat(10), "b".repeat(99)).as_bytes()).unwrap().0,
        "a".repeat(10).as_bytes()
    );
    assert!(split_ustar_path("a".repeat(101).as_bytes()).is_none());
}

/// A name and a link target that are not UTF-8 (names of the file system on Unix) are written and read as bytes, in a
/// PAX header, as Go's writer and reader keep them; the text of the header shows them with U+FFFD.
#[test]
fn tar_names_that_are_not_utf8() {
    let mut h = Header { typeflag: TYPE_SYMLINK, ..Default::default() };
    h.set_name_bytes(b"w/caf\xe9.txt".to_vec());
    h.set_linkname_bytes(b"d\xff/x".to_vec());
    let mut e = Header { typeflag: TYPE_REG, size: 1, ..Default::default() };
    e.set_name_bytes(b"w/caf\xe8.txt".to_vec());
    let mut tw = TarWriter::new(Vec::new());
    tw.write_header(&h).unwrap();
    tw.write_header(&e).unwrap();
    tw.write_all(b"x").unwrap();
    let raw = tw.finish().unwrap();
    let mut tr = TarReader::new(&raw[..]);
    let got = tr.next().unwrap().unwrap();
    assert_eq!((got.name_bytes(), got.linkname_bytes()), (&b"w/caf\xe9.txt"[..], &b"d\xff/x"[..]));
    assert_eq!((got.name.as_str(), got.linkname.as_str()), ("w/caf\u{fffd}.txt", "d\u{fffd}/x"));
    assert_eq!(got, h);
    let got = tr.next().unwrap().unwrap();
    assert_eq!(got.name_bytes(), b"w/caf\xe8.txt");
    assert!(tr.next().unwrap().is_none());
    // a UTF-8 name keeps no copy of its bytes
    let mut u = Header::default();
    u.set_name_bytes("w/é".as_bytes().to_vec());
    assert_eq!((u.name.as_str(), u.name_raw.as_deref()), ("w/é", None));
}

/// A file of `size` bytes whose data is at `datas` (offset and length; the rest is holes): its bytes, and the data
/// that an archive stores for it.
pub(crate) fn sparse_file(size: i64, datas: &[(i64, i64)]) -> (Vec<u8>, Vec<u8>) {
    let mut logical = vec![0u8; size as usize];
    for &(off, len) in datas {
        for i in off..off + len {
            logical[i as usize] = sparse_byte(i);
        }
    }
    (logical, sparse_stored(datas))
}

fn sparse_byte(i: i64) -> u8 {
    (i % 251) as u8 | 1
}

fn sparse_stored(datas: &[(i64, i64)]) -> Vec<u8> {
    datas.iter().flat_map(|&(off, len)| (off..off + len).map(sparse_byte)).collect()
}

fn pad(out: &mut Vec<u8>) {
    out.resize(out.len().div_ceil(BLOCK) * BLOCK, 0);
}

/// A number of a header field: octal, or base-256 when it does not fit, as GNU tar writes it.
fn put_numeric(b: &mut [u8], x: i64) {
    if fits_octal(x, b.len()) {
        return format_octal(b, x);
    }
    b.fill(0);
    let n = b.len();
    b[n - 8..].copy_from_slice(&x.to_be_bytes());
    b[0] |= 0x80;
}

/// A header block of the old GNU format, which `f` completes, with its checksum.
fn gnu_block(typeflag: u8, name: &str, size: i64, f: impl FnOnce(&mut [u8; BLOCK])) -> [u8; BLOCK] {
    let mut b = [0u8; BLOCK];
    b[..name.len()].copy_from_slice(name.as_bytes());
    format_octal(&mut b[100..108], 0o644);
    format_octal(&mut b[108..116], 0);
    format_octal(&mut b[116..124], 0);
    format_octal(&mut b[124..136], size);
    format_octal(&mut b[136..148], 0);
    b[156] = typeflag;
    b[257..265].copy_from_slice(b"ustar  \0");
    f(&mut b);
    b[148..156].fill(b' ');
    let sum: i64 = b.iter().map(|&c| c as i64).sum();
    format_octal(&mut b[148..155], sum);
    b
}

/// An old GNU sparse entry (`S`), as GNU tar writes it: four fragments in the header, 21 in each extension block
/// after it, then the stored data.
fn gnu_sparse_entry(name: &str, size: i64, datas: &[(i64, i64)], stored: &[u8]) -> Vec<u8> {
    let put = |b: &mut [u8], at: usize, e: &[(i64, i64)]| {
        for (i, &(o, l)) in e.iter().enumerate() {
            format_octal(&mut b[at + i * 24..at + i * 24 + 12], o);
            format_octal(&mut b[at + i * 24 + 12..at + i * 24 + 24], l);
        }
    };
    let (first, rest) = datas.split_at(datas.len().min(4));
    let chunks: Vec<&[(i64, i64)]> = rest.chunks(21).collect();
    let mut out = gnu_block(TYPE_GNU_SPARSE, name, stored.len() as i64, |b| {
        put(b, 386, first);
        b[482] = u8::from(!chunks.is_empty());
        put_numeric(&mut b[483..495], size);
    })
    .to_vec();
    for (i, c) in chunks.iter().enumerate() {
        let mut e = [0u8; BLOCK];
        put(&mut e, 0, c);
        e[504] = u8::from(i + 1 < chunks.len());
        out.extend(e);
    }
    out.extend(stored);
    pad(&mut out);
    out
}

/// A PAX header with `records`, then a regular entry with `data`.
fn pax_entry(records: &[(&str, &[u8])], name: &str, data: &[u8]) -> Vec<u8> {
    let rec: Vec<u8> = records.iter().flat_map(|(k, v)| pax_record(k, v)).collect();
    let mut tw = TarWriter::new(Vec::new());
    let x =
        Header { typeflag: TYPE_X_HEADER, name: "PaxHeaders/f".into(), size: rec.len() as i64, ..Default::default() };
    tw.write_header(&x).unwrap();
    tw.write_all(&rec).unwrap();
    let h =
        Header { typeflag: TYPE_REG, name: name.into(), mode: 0o644, size: data.len() as i64, ..Default::default() };
    tw.write_header(&h).unwrap();
    tw.write_all(data).unwrap();
    let mut out = tw.into_inner();
    pad(&mut out);
    out
}

/// One tar entry named `name` for a sparse file in each format of GNU tar (old GNU, PAX 0.0, 0.1 and 1.0), without
/// the end of the archive.
pub(crate) fn sparse_entries(name: &str, size: i64, datas: &[(i64, i64)]) -> Vec<(&'static str, Vec<u8>)> {
    let stored = sparse_stored(datas);
    let n = datas.len().to_string();
    let size_s = size.to_string();
    let map: Vec<String> = datas.iter().flat_map(|(o, l)| [o.to_string(), l.to_string()]).collect();
    let mut v00: Vec<(&str, &[u8])> =
        vec![("GNU.sparse.size", size_s.as_bytes()), ("GNU.sparse.numblocks", n.as_bytes())];
    for pair in map.chunks(2) {
        v00.push(("GNU.sparse.offset", pair[0].as_bytes()));
        v00.push(("GNU.sparse.numbytes", pair[1].as_bytes()));
    }
    let joined = map.join(",");
    let v01: Vec<(&str, &[u8])> = vec![
        ("GNU.sparse.size", size_s.as_bytes()),
        ("GNU.sparse.numblocks", n.as_bytes()),
        ("GNU.sparse.map", joined.as_bytes()),
        ("GNU.sparse.name", name.as_bytes()),
    ];
    let mut data10 = format!("{n}\n{}", map.iter().map(|x| format!("{x}\n")).collect::<String>()).into_bytes();
    pad(&mut data10);
    data10.extend(&stored);
    let v10: Vec<(&str, &[u8])> = vec![
        ("GNU.sparse.major", b"1"),
        ("GNU.sparse.minor", b"0"),
        ("GNU.sparse.name", name.as_bytes()),
        ("GNU.sparse.realsize", size_s.as_bytes()),
    ];
    vec![
        ("gnu", gnu_sparse_entry(name, size, datas, &stored)),
        ("pax 0.0", pax_entry(&v00, name, &stored)),
        ("pax 0.1", pax_entry(&v01, &format!("GNUSparseFile.0/{name}"), &stored)),
        ("pax 1.0", pax_entry(&v10, &format!("GNUSparseFile.0/{name}"), &data10)),
    ]
}

fn read_one(raw: &[u8]) -> io::Result<(Header, Vec<u8>)> {
    let mut tr = TarReader::new(raw);
    let h = tr.next()?.expect("an entry");
    let mut data = Vec::new();
    tr.read_to_end(&mut data)?;
    assert!(tr.next()?.is_none());
    Ok((h, data))
}

/// Sparse files are read whole, their holes as zeros, in every format of GNU tar, as Go's reader gives them.
#[test]
fn tar_sparse_files() {
    let many: Vec<(i64, i64)> = (0..30).map(|i| (i * 1000 + 7, 1 + i % 5)).collect();
    let cases: Vec<(i64, Vec<(i64, i64)>)> = vec![
        (10_000, vec![(0, 3), (5000, 4), (9998, 2)]),
        (10_000, vec![(512, 1024), (4096, 512), (9000, 1000)]),
        (10_000, vec![(100, 600)]),               // a hole at the end
        (10_000, vec![(512, 1024), (10_000, 0)]), // and the empty fragment that GNU tar ends a map with
        (700, vec![]),                            // only a hole
        (0, vec![]),                              // empty
        (31_000, many),                           // two extension blocks in the old GNU format
        (4096, vec![(0, 4096)]),                  // no hole
        (9000, vec![(0, 0), (512, 512)]),         // an empty fragment
    ];
    let dir = tempdir();
    for (size, datas) in &cases {
        let want = sparse_file(*size, datas).0;
        for (format, mut raw) in sparse_entries("d/sparse", *size, datas) {
            raw.extend([0u8; 1024]);
            let (h, data) = read_one(&raw).unwrap_or_else(|e| panic!("{format} {datas:?}: {e}"));
            if datas.is_empty() && format.starts_with("pax 0.") {
                // Go knows these formats by a `GNU.sparse.map` that is not empty: the entry is read as stored
                assert_eq!((h.size, data.len()), (0, 0), "{format}");
                continue;
            }
            assert_eq!((h.name.as_str(), h.size), ("d/sparse", *size), "{format} {datas:?}");
            assert!(data == want, "{format} {datas:?}: wrong data");
            // the same through reads of every size
            let mut tr = TarReader::new(&raw[..]);
            tr.next().unwrap();
            let (mut got, mut buf) = (Vec::<u8>::new(), [0u8; 777]);
            for k in (1..).cycle() {
                match tr.read(&mut buf[..k % 777 + 1]).unwrap() {
                    0 => break,
                    n => got.extend(&buf[..n]),
                }
            }
            assert!(got == want, "{format} {datas:?}: wrong data in small reads");
            // GNU tar reads the archive the same (and so checks how it is made here). It starts the data of every
            // fragment on a block and ends the file at the end of the last fragment, which Go does not, so only maps
            // of whole blocks that reach the size are checked with it.
            let aligned = datas.iter().rev().skip(1).all(|&(_, l)| l % BLOCK as i64 == 0)
                && datas.last().is_some_and(|&(o, l)| o + l == *size);
            let gnu = Command::new("tar").arg("--version").output().is_ok_and(|o| o.stdout.starts_with(b"tar (GNU"));
            if gnu && aligned {
                let out = dir.join("x");
                let _ = std::fs::remove_dir_all(&out);
                std::fs::create_dir_all(&out).unwrap();
                let mut child =
                    Command::new("tar").arg("xf").arg("-").current_dir(&out).stdin(Stdio::piped()).spawn().unwrap();
                child.stdin.take().unwrap().write_all(&raw).unwrap();
                assert!(child.wait().unwrap().success(), "{format} {datas:?}");
                assert!(std::fs::read(out.join("d/sparse")).unwrap() == want, "{format} {datas:?}: GNU tar");
            }
        }
    }
    let _ = std::fs::remove_dir_all(&dir);
}

/// A sparse map that does not hold together, or that would make the reader allocate or write without bound, is an
/// error, with Go's texts.
#[test]
fn tar_sparse_errors() {
    let end = |mut v: Vec<u8>| {
        v.extend([0u8; 1024]);
        v
    };
    let err = |raw: &[u8]| read_one(raw).unwrap_err().to_string();
    // less stored data than the map names, and more
    let (_, stored) = sparse_file(100, &[(0, 10)]);
    let short = end(gnu_sparse_entry("f", 100, &[(0, 10)], &stored[..5]));
    assert_eq!(err(&short), "archive/tar: sparse file references non-existent data");
    let long = end(gnu_sparse_entry("f", 100, &[(0, 5)], &stored));
    assert_eq!(err(&long), "archive/tar: sparse file contains unreferenced data");
    // fragments that overlap, are out of order, or pass the end
    for datas in [vec![(0, 10), (5, 10)], vec![(50, 1), (10, 1)], vec![(95, 10)], vec![(-1, 2)]] {
        let raw = end(gnu_sparse_entry("f", 100, &datas, &[]));
        assert_eq!(err(&raw), "archive/tar: invalid tar header", "{datas:?}");
    }
    // a file of 1 TiB in a few blocks (and one just within the limit, which is read)
    let ok = gnu_sparse_entry("f", MAX_SPARSE_SIZE, &[(0, 1)], b"x");
    let mut tr = TarReader::new(&ok[..]);
    assert_eq!(tr.next().unwrap().unwrap().size, MAX_SPARSE_SIZE);
    let mut first = [9u8; 3];
    tr.read_exact(&mut first).unwrap();
    assert_eq!(first, [b'x', 0, 0]);
    for (format, raw) in sparse_entries("f", 1 << 40, &[(0, 1)]) {
        assert_eq!(err(&end(raw)), "archive/tar: sparse file too large", "{format}");
    }
    // an old GNU map of more than 1 MiB of extension blocks
    let mut raw = gnu_block(TYPE_GNU_SPARSE, "f", 0, |b| b[482] = 1).to_vec();
    for _ in 0..2100 {
        let mut e = [0u8; BLOCK];
        e[504] = 1;
        raw.extend(e);
    }
    assert_eq!(err(&end(raw)), "archive/tar: sparse map too long");
    // an extension block that is not there, and a `S` entry that is not of the GNU format
    let cut = gnu_block(TYPE_GNU_SPARSE, "f", 0, |b| b[482] = 1);
    assert_eq!(err(&cut), "unexpected EOF");
    let star = gnu_block(TYPE_GNU_SPARSE, "f", 0, |b| b[257..265].copy_from_slice(b"ustar\x0000"));
    assert_eq!(err(&end(star.to_vec())), "archive/tar: invalid tar header");
    // a PAX 1.0 map that claims a huge count, or ends before its numbers
    let v10: [(&str, &[u8]); 3] =
        [("GNU.sparse.major", b"1"), ("GNU.sparse.minor", b"0"), ("GNU.sparse.realsize", b"9")];
    let mut huge = b"100000000\n".to_vec();
    huge.resize(1 << 21, b'7');
    assert_eq!(err(&end(pax_entry(&v10, "f", &huge))), "archive/tar: sparse map too long");
    assert_eq!(err(&end(pax_entry(&v10, "f", b"2\n1\n1\n"))), "unexpected EOF");
    assert_eq!(err(&end(pax_entry(&v10, "f", &[b'x'; 512]))), "unexpected EOF");
    let mut bad = b"1\nx\n1\n".to_vec();
    pad(&mut bad);
    assert_eq!(err(&end(pax_entry(&v10, "f", &bad))), "archive/tar: invalid tar header");
    // PAX 0.1 and 0.0 maps that do not match their count or are out of order
    let v01: [(&str, &[u8]); 2] = [("GNU.sparse.numblocks", b"2"), ("GNU.sparse.map", b"0,1")];
    assert_eq!(err(&end(pax_entry(&v01, "f", b"x"))), "archive/tar: invalid tar header");
    let v00: [(&str, &[u8]); 3] =
        [("GNU.sparse.numblocks", b"1"), ("GNU.sparse.numbytes", b"1"), ("GNU.sparse.offset", b"0")];
    assert_eq!(err(&end(pax_entry(&v00, "f", b"x"))), "archive/tar: invalid tar header");
    // an unknown version is not sparse: the entry is read as stored
    let v: [(&str, &[u8]); 2] = [("GNU.sparse.major", b"2"), ("GNU.sparse.map", b"0,1")];
    assert_eq!(read_one(&end(pax_entry(&v, "f", b"abc"))).unwrap().1, b"abc");
}

/// Sparse files that GNU tar writes, with `--sparse` in the GNU format (`S` entries with extension blocks) and in
/// the PAX formats, read back as the file.
#[cfg(unix)]
#[test]
fn tar_sparse_files_of_gnu_tar() {
    let Ok(v) = Command::new("tar").arg("--version").output() else {
        eprintln!("no tar: skipped");
        return;
    };
    if !v.stdout.starts_with(b"tar (GNU") {
        eprintln!("not GNU tar: skipped");
        return;
    }
    let src = tempdir();
    let path = src.join("sparse");
    {
        use std::io::{Seek, SeekFrom};
        let mut f = std::fs::File::create(&path).unwrap();
        for i in 0..30u64 {
            f.seek(SeekFrom::Start(i * 3 * 4096)).unwrap();
            f.write_all(&sample(4096 + i as usize)[..4096]).unwrap();
        }
        f.set_len(30 * 3 * 4096 + 10_000).unwrap();
    }
    let want = std::fs::read(&path).unwrap();
    let formats: [&[&str]; 4] = [
        &["--format=gnu"],
        &["--format=pax"],
        &["--format=pax", "--sparse-version=0.1"],
        &["--format=pax", "--sparse-version=0.0"],
    ];
    for f in formats {
        let out = Command::new("tar").args(["--sparse", "-czf", "-"]).args(f).arg("sparse").current_dir(&src).output();
        let out = out.unwrap();
        assert!(out.status.success(), "{f:?}");
        let got = entries(&out.stdout).unwrap_or_else(|e| panic!("{f:?}: {e}"));
        assert_eq!(got.len(), 1, "{f:?}");
        assert_eq!((got[0].0.name.as_str(), got[0].0.size), ("sparse", want.len() as i64), "{f:?}");
        assert!(got[0].1 == want, "{f:?}: wrong data");
    }
    let _ = std::fs::remove_dir_all(&src);
}
