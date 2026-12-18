//! A writer which the command, the linter and its threads share: stdout, stderr, or a buffer in tests.

use std::io::{self, Write};
use std::sync::{Arc, Mutex};

/// A shared writer. Clones write to the same place. Each `write_all` is done under a lock, so lines written by
/// several threads do not interleave.
#[derive(Clone)]
pub struct Output {
    w: Arc<Mutex<Box<dyn Write + Send>>>,
    terminal: bool,
}

impl Output {
    /// The writer; `terminal` says whether it is a terminal (for the colors and the hints).
    pub fn new(w: impl Write + Send + 'static, terminal: bool) -> Output {
        Output { w: Arc::new(Mutex::new(Box::new(w))), terminal }
    }

    /// A writer which drops everything (`io.Discard`).
    pub fn discard() -> Output {
        Output::new(io::sink(), false)
    }

    /// A buffer, for tests: the second value reads what was written.
    pub fn buffer() -> (Output, SharedBuf) {
        let b = SharedBuf::default();
        (Output::new(b.clone(), false), b)
    }

    pub fn is_terminal(&self) -> bool {
        self.terminal
    }

    /// Writes the text, ignoring errors like `fmt.Fprint` callers of v2 do.
    pub fn write_str(&self, s: &str) {
        let _ = self.w.lock().unwrap_or_else(|e| e.into_inner()).write_all(s.as_bytes());
    }
}

impl Write for Output {
    fn write(&mut self, buf: &[u8]) -> io::Result<usize> {
        self.w.lock().unwrap_or_else(|e| e.into_inner()).write(buf)
    }

    fn write_all(&mut self, buf: &[u8]) -> io::Result<()> {
        self.w.lock().unwrap_or_else(|e| e.into_inner()).write_all(buf)
    }

    fn flush(&mut self) -> io::Result<()> {
        self.w.lock().unwrap_or_else(|e| e.into_inner()).flush()
    }
}

/// A buffer which an [`Output`] writes into.
#[derive(Clone, Default)]
pub struct SharedBuf(Arc<Mutex<Vec<u8>>>);

impl SharedBuf {
    /// What was written so far, as text.
    pub fn text(&self) -> String {
        String::from_utf8_lossy(&self.0.lock().unwrap_or_else(|e| e.into_inner())).into_owned()
    }
}

impl Write for SharedBuf {
    fn write(&mut self, buf: &[u8]) -> io::Result<usize> {
        self.0.lock().unwrap_or_else(|e| e.into_inner()).extend_from_slice(buf);
        Ok(buf.len())
    }

    fn flush(&mut self) -> io::Result<()> {
        Ok(())
    }
}
