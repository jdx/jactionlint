//! The workflow commands that steps print (wfcmd.go) and the files they write for the runner (filecmd.go).

use std::collections::BTreeMap;
use std::io::{self, Read, Write};

/// `command`: a workflow command, `::name key=value,key=value::message`, found on a line of a step's output.
#[derive(Debug, Clone, PartialEq, Eq, Default)]
pub struct WfCommand {
    pub name: String,
    pub props: BTreeMap<String, String>,
    pub message: String,
}

/// `strings.NewReplacer(pairs...).Replace(s)`: at each position, the first pair whose old text starts there.
fn replace_all(s: &str, pairs: &[(&str, &str)]) -> String {
    let mut out = String::with_capacity(s.len());
    let mut i = 0;
    'outer: while i < s.len() {
        for (old, new) in pairs {
            if s[i..].starts_with(old) {
                out.push_str(new);
                i += old.len();
                continue 'outer;
            }
        }
        let c = s[i..].chars().next().unwrap_or('\0');
        out.push(c);
        i += c.len_utf8();
    }
    out
}

fn message_unescape(s: &str) -> String {
    replace_all(s, &[("%0D", "\r"), ("%0A", "\n"), ("%25", "%")])
}

fn property_unescape(s: &str) -> String {
    replace_all(s, &[("%0D", "\r"), ("%0A", "\n"), ("%3A", ":"), ("%2C", ","), ("%25", "%")])
}

/// `parseCommand`: parses a line as a workflow command; `None` when the line is not one.
pub fn parse_command(line: &str) -> Option<WfCommand> {
    let rest = line.strip_prefix("::")?;
    let end = rest.find("::")?;
    let (head, msg) = (&rest[..end], &rest[end + 2..]);
    let (name, props) = head.split_once(' ').unwrap_or((head, ""));
    if name.is_empty() || name.contains([' ', '\t']) {
        return None;
    }
    let mut c = WfCommand { name: crate::util::lower(name), message: message_unescape(msg), ..Default::default() };
    for kv in props.split(',') {
        let kv = crate::util::trim_space(kv);
        if kv.is_empty() {
            continue;
        }
        let (k, v) = kv.split_once('=').unwrap_or((kv, ""));
        c.props.insert(crate::util::lower(crate::util::trim_space(k)), property_unescape(v));
    }
    Some(c)
}

/// `lineSink`: turns a byte stream into lines and hands each to `handle`, without the line ending. [`LineSink::close`]
/// flushes a last line without one.
pub struct LineSink<F: FnMut(&str)> {
    buf: Vec<u8>,
    handle: F,
}

impl<F: FnMut(&str)> LineSink<F> {
    pub fn new(handle: F) -> LineSink<F> {
        LineSink { buf: Vec::new(), handle }
    }

    fn emit(&mut self, b: &[u8]) {
        let s = String::from_utf8_lossy(b);
        (self.handle)(s.strip_suffix('\r').unwrap_or(&s));
    }

    /// `Close`.
    pub fn close(&mut self) {
        if !self.buf.is_empty() {
            let b = std::mem::take(&mut self.buf);
            self.emit(&b);
        }
    }
}

impl<F: FnMut(&str)> Write for LineSink<F> {
    fn write(&mut self, p: &[u8]) -> io::Result<usize> {
        self.buf.extend_from_slice(p);
        loop {
            let Some(i) = self.buf.iter().position(|&b| b == b'\n') else {
                if self.buf.len() > 1 << 20 {
                    // a line without end: do not hold the whole output
                    let b = std::mem::take(&mut self.buf);
                    let s = String::from_utf8_lossy(&b).into_owned();
                    (self.handle)(&s);
                }
                return Ok(p.len());
            };
            let line: Vec<u8> = self.buf.drain(..=i).collect();
            self.emit(&line[..i]);
        }
    }

    fn flush(&mut self) -> io::Result<()> {
        Ok(())
    }
}

/// `annotation`: an `::error::`, `::warning::` or `::notice::` of a step.
#[derive(Debug, Clone, Default)]
pub struct Annotation {
    pub level: String,
    pub title: String,
    pub file: String,
    pub line: String,
    pub col: String,
    pub msg: String,
}

impl std::fmt::Display for Annotation {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        let mut loc = String::new();
        if !self.file.is_empty() {
            loc.push_str(&self.file);
            if !self.line.is_empty() {
                loc.push(':');
                loc.push_str(&self.line);
                if !self.col.is_empty() {
                    loc.push(':');
                    loc.push_str(&self.col);
                }
            }
            loc.push_str(": ");
        }
        let title = if self.title.is_empty() { String::new() } else { format!("{}: ", self.title) };
        write!(f, "{}: {loc}{title}{}", self.level, self.msg)
    }
}

/// `maxFileCommand`: bounds what the runner reads from a file a step wrote: the step is not trusted.
const MAX_FILE_COMMAND: u64 = 8 << 20;

/// `readFileCommand`: reads a file that a step could write to, without following a symlink the step put in its
/// place or in the place of its directory (a step in a job container can replace both, since the directory of the
/// step files is mounted into the container), and only when it is a regular file: a named pipe would block the
/// runner. A file that does not exist is empty.
pub fn read_file_command(path: &str) -> Result<String, String> {
    let replaced = |e: &io::Error| {
        format!("cannot read {path} (a step replaced it?): {}", crate::util::path_error("open", path, e))
    };
    let mut f = match open_file_command(path) {
        Ok(f) => f,
        Err(e) if e.kind() == io::ErrorKind::NotFound => return Ok(String::new()),
        Err(e) => return Err(replaced(&e)),
    };
    let st = f.metadata().map_err(|e| crate::util::path_error("stat", path, &e))?;
    if !st.is_file() {
        return Err(format!("{path} is not a regular file"));
    }
    let mut b = Vec::new();
    (&mut f).take(MAX_FILE_COMMAND + 1).read_to_end(&mut b).map_err(|e| crate::util::path_error("read", path, &e))?;
    if b.len() as u64 > MAX_FILE_COMMAND {
        return Err(format!("{path} is larger than {MAX_FILE_COMMAND} bytes"));
    }
    Ok(String::from_utf8_lossy(&b).into_owned())
}

/// Opens a file of a step: its directory without following a link, then the file in it without following a link
/// and without blocking (the caller refuses what is not a regular file).
#[cfg(unix)]
fn open_file_command(path: &str) -> io::Result<std::fs::File> {
    use std::ffi::CString;
    use std::os::fd::{AsRawFd, FromRawFd, OwnedFd};
    let (dir, name) = (crate::util::dir(path), crate::util::base(path));
    let c = |s: &str| CString::new(s).map_err(|_| io::Error::from(io::ErrorKind::InvalidInput));
    let (cdir, cname) = (c(&dir)?, c(&name)?);
    // SAFETY: a valid C string; the descriptor is owned below
    let dfd =
        unsafe { libc::open(cdir.as_ptr(), libc::O_RDONLY | libc::O_DIRECTORY | libc::O_NOFOLLOW | libc::O_CLOEXEC) };
    if dfd < 0 {
        return Err(io::Error::last_os_error());
    }
    // SAFETY: dfd was just opened and is owned by nothing else
    let dfd = unsafe { OwnedFd::from_raw_fd(dfd) };
    // SAFETY: a valid descriptor and C string
    let fd = unsafe {
        libc::openat(
            dfd.as_raw_fd(),
            cname.as_ptr(),
            libc::O_RDONLY | libc::O_NOFOLLOW | libc::O_NONBLOCK | libc::O_CLOEXEC,
        )
    };
    if fd < 0 {
        return Err(io::Error::last_os_error());
    }
    // SAFETY: fd was just opened and is owned by nothing else
    Ok(std::fs::File::from(unsafe { OwnedFd::from_raw_fd(fd) }))
}

/// Steps do not run on Windows. A reparse point is opened as itself, so the check for a regular file refuses a link.
#[cfg(not(unix))]
fn open_file_command(path: &str) -> io::Result<std::fs::File> {
    let mut o = std::fs::OpenOptions::new();
    o.read(true);
    #[cfg(windows)]
    {
        use std::os::windows::fs::OpenOptionsExt;
        const FILE_FLAG_OPEN_REPARSE_POINT: u32 = 0x0020_0000;
        o.custom_flags(FILE_FLAG_OPEN_REPARSE_POINT);
    }
    o.open(path)
}

/// `parseKeyValues`: parses the format of GITHUB_ENV, GITHUB_OUTPUT and GITHUB_STATE: `name=value` lines and
/// `name<<DELIMITER` blocks that end with a line holding DELIMITER. Later entries win and the order is kept.
pub fn parse_key_values(text: &str) -> (Vec<String>, BTreeMap<String, String>, Option<String>) {
    let mut keys: Vec<String> = Vec::new();
    let mut vals: BTreeMap<String, String> = BTreeMap::new();
    let mut set = |keys: &mut Vec<String>, k: &str, v: String| {
        if !vals.contains_key(k) {
            keys.push(k.to_string());
        }
        vals.insert(k.to_string(), v);
    };
    let text = text.replace("\r\n", "\n");
    let lines: Vec<&str> = text.split('\n').collect();
    let mut i = 0;
    let mut err = None;
    while i < lines.len() {
        let line = lines[i];
        if line.is_empty() {
            i += 1;
            continue;
        }
        let eq = line.find('=');
        let hd = line.find("<<");
        if let Some(hd) = hd
            && eq.is_none_or(|eq| hd < eq)
        {
            let (key, delim) = (&line[..hd], &line[hd + 2..]);
            if key.is_empty() || delim.is_empty() {
                err = Some(format!("invalid format {}", jactionlint_core::gofmt::go_quote(line)));
                break;
            }
            let mut body: Vec<&str> = Vec::new();
            let mut j = i + 1;
            while j < lines.len() {
                if lines[j] == delim {
                    break;
                }
                body.push(lines[j]);
                j += 1;
            }
            if j >= lines.len() {
                err = Some(format!(
                    "matching delimiter {} not found for {}",
                    jactionlint_core::gofmt::go_quote(delim),
                    jactionlint_core::gofmt::go_quote(key)
                ));
                break;
            }
            set(&mut keys, key, body.join("\n"));
            i = j + 1;
            continue;
        }
        match eq {
            Some(eq) if eq >= 1 => set(&mut keys, &line[..eq], line[eq + 1..].to_string()),
            _ => {
                err = Some(format!("invalid format {}", jactionlint_core::gofmt::go_quote(line)));
                break;
            }
        }
        i += 1;
    }
    drop(set);
    (keys, vals, err)
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::io::Write;

    /// The files of a step are read without following a link in their place or in the place of their directory,
    /// and only when they are regular files: a named pipe would block the runner.
    #[cfg(unix)]
    #[test]
    fn read_file_command_refuses_links_and_pipes() {
        let d = crate::fetch::tests::TempDir::new();
        let s = |p: &std::path::Path| p.to_string_lossy().into_owned();
        let victim = d.0.join("victim");
        std::fs::create_dir(&victim).unwrap();
        std::fs::write(victim.join("env"), "LEAK=host\n").unwrap();
        let step = d.0.join("step-1");
        std::fs::create_dir(&step).unwrap();
        std::fs::write(step.join("env"), "A=1\n").unwrap();
        assert_eq!(read_file_command(&s(&step.join("env"))).unwrap(), "A=1\n");
        assert_eq!(read_file_command(&s(&step.join("missing"))).unwrap(), "");
        assert_eq!(read_file_command(&s(&d.0.join("gone/env"))).unwrap(), "");
        // a link in the place of the file
        std::os::unix::fs::symlink(victim.join("env"), step.join("output")).unwrap();
        let err = read_file_command(&s(&step.join("output"))).unwrap_err();
        assert!(err.contains("a step replaced it?"), "{err}");
        // a link in the place of the directory
        let moved = d.0.join("step-2");
        std::os::unix::fs::symlink(&victim, &moved).unwrap();
        let err = read_file_command(&s(&moved.join("env"))).unwrap_err();
        assert!(err.contains("a step replaced it?"), "{err}");
        // a named pipe, with no writer: the read must not wait for one
        let fifo = step.join("state");
        let c = std::ffi::CString::new(s(&fifo)).unwrap();
        // SAFETY: a valid C string
        assert_eq!(unsafe { libc::mkfifo(c.as_ptr(), 0o600) }, 0);
        let (tx, rx) = std::sync::mpsc::channel();
        let p = s(&fifo);
        std::thread::spawn(move || tx.send(read_file_command(&p)).unwrap());
        let r = rx.recv_timeout(std::time::Duration::from_secs(10)).expect("reading a named pipe blocked");
        assert!(r.unwrap_err().contains("is not a regular file"));
    }

    /// `TestParseCommand`.
    #[test]
    fn test_parse_command() {
        let cmd = |name: &str, props: &[(&str, &str)], message: &str| WfCommand {
            name: name.to_string(),
            props: props.iter().map(|(k, v)| (k.to_string(), v.to_string())).collect(),
            message: message.to_string(),
        };
        let cases: Vec<(&str, Option<WfCommand>)> = vec![
            ("::error::boom", Some(cmd("error", &[], "boom"))),
            (
                "::warning file=a.go,line=3,col=4,title=T::msg",
                Some(cmd("warning", &[("file", "a.go"), ("line", "3"), ("col", "4"), ("title", "T")], "msg")),
            ),
            ("::ERROR::case", Some(cmd("error", &[], "case"))),
            ("::set-output name=x::a%0Ab%25", Some(cmd("set-output", &[("name", "x")], "a\nb%"))),
            ("::notice file=a%2Cb%3Ac::m", Some(cmd("notice", &[("file", "a,b:c")], "m"))),
            ("::endgroup::", Some(cmd("endgroup", &[], ""))),
            ("::group::Title with spaces", Some(cmd("group", &[], "Title with spaces"))),
            ("plain text", None),
            ("::no-end", None),
            (":: ::x", None),
            ("  ::error::indented", None),
        ];
        for (line, want) in cases {
            let got = parse_command(line);
            assert_eq!(
                got.as_ref().map(|c| (&c.name, &c.props, &c.message)),
                want.as_ref().map(|c| (&c.name, &c.props, &c.message)),
                "{line:?}"
            );
        }
    }

    /// `TestParseKeyValues`.
    #[test]
    fn test_parse_key_values() {
        let (keys, vals, err) = parse_key_values("A=1\nB=two=2\nC<<EOF\nline1\n\nline3\nEOF\nA=override\nD=\n");
        assert_eq!(err, None);
        assert_eq!(keys.join(","), "A,B,C,D");
        assert_eq!(vals["A"], "override");
        assert_eq!(vals["B"], "two=2");
        assert_eq!(vals["C"], "line1\n\nline3");
        assert_eq!(vals["D"], "");
        for bad in ["novalue", "=x", "K<<EOF\nnever closed", "K<<\nx\n", "<<EOF\nx\nEOF"] {
            assert!(parse_key_values(bad).2.is_some(), "{bad:?} must fail");
        }
        let (_, vals, _) = parse_key_values("K<<EOF\r\nwin\r\nEOF\r\n");
        assert_eq!(vals["K"], "win", "CRLF");
    }

    /// `TestLineSink`.
    #[test]
    fn test_line_sink() {
        let mut lines: Vec<String> = Vec::new();
        {
            let mut s = LineSink::new(|l: &str| lines.push(l.to_string()));
            s.write_all(b"one\ntw").unwrap();
            s.write_all(b"o\r\nthree").unwrap();
            s.close();
        }
        assert_eq!(lines.join("|"), "one|two|three");
    }
}
