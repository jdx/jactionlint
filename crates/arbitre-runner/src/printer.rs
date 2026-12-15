//! The transcript of a run (printer.go) and the masking of secrets in it (mask.go).

use std::io::Write;
use std::sync::{Arc, Mutex, RwLock};
use std::time::Duration;

/// Where a [`Printer`] writes.
pub type Out = Arc<Mutex<dyn Write + Send>>;

enum Sink {
    Out(Out),
    /// The lines of a job that runs next to others, written to the parent at once by [`Printer::flush`].
    Buffer(Mutex<Vec<u8>>, Arc<Printer>),
}

/// `Printer`: writes the transcript of a run. Lines of one step are indented under its header. It is safe for use
/// from several threads.
pub struct Printer {
    sink: Sink,
    show_time: bool,
    /// Whether results are colored, as fatih/color decides it for the standard output in v2.
    color: bool,
    /// Hides the secrets in every line, the headers and the notes of the runner as well as the output of the steps,
    /// which is masked before it gets here too: a step's name can hold `${{ secrets.X }}`. v2 masks only the output.
    masker: Option<Arc<Masker>>,
}

/// `label`: names a step in the transcript: "step 3", "step 3.1" for a step inside the composite action of step 3,
/// "post step 3" for the post step of the action of step 3.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Label(pub String);

impl Label {
    pub fn indent(&self) -> usize {
        1 + self.0.matches('.').count()
    }
}

impl std::fmt::Display for Label {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str(&self.0)
    }
}

/// `paint`: the text in the color of the result, with the escapes of fatih/color.
pub fn paint(color: bool, result: &str, text: &str) -> String {
    if !color {
        return text.to_string();
    }
    let code = match result {
        "success" => 32,
        "failure" | "cancelled" => 31,
        "skipped" => 33,
        _ => return text.to_string(),
    };
    format!("\x1b[{code}m{text}\x1b[0m")
}

impl Printer {
    /// `newPrinter`.
    pub fn new(out: Out, show_time: bool, color: bool) -> Arc<Printer> {
        Arc::new(Printer { sink: Sink::Out(out), show_time, color, masker: None })
    }

    /// [`Printer::new`] with the masker of the run applied to every line.
    pub fn new_masked(out: Out, show_time: bool, color: bool, masker: Arc<Masker>) -> Arc<Printer> {
        Arc::new(Printer { sink: Sink::Out(out), show_time, color, masker: Some(masker) })
    }

    pub fn color(&self) -> bool {
        self.color
    }

    pub fn paint(&self, result: &str, text: &str) -> String {
        paint(self.color, result, text)
    }

    fn line(&self, indent: usize, text: &str) {
        let masked;
        let text = match &self.masker {
            Some(m) => {
                masked = m.mask(text);
                &masked
            }
            None => text,
        };
        let s = format!("{}{text}\n", "  ".repeat(indent));
        match &self.sink {
            Sink::Out(o) => {
                let mut o = o.lock().unwrap_or_else(|e| e.into_inner());
                let _ = o.write_all(s.as_bytes());
                let _ = o.flush();
            }
            Sink::Buffer(b, _) => b.lock().unwrap_or_else(|e| e.into_inner()).extend_from_slice(s.as_bytes()),
        }
    }

    pub fn job_start(&self, name: &str) {
        self.line(0, &format!("[job] {name}"));
    }

    pub fn job_skip(&self, name: &str, why: &str) {
        self.line(0, &format!("[job] {name}: {} ({why})", self.paint("skipped", "skipped")));
    }

    pub fn job_end(&self, name: &str, result: &str, d: Duration) {
        self.line(0, &format!("[job] {name}: {}{}", self.paint(result, result), self.dur(d)));
    }

    pub fn step_start(&self, n: &Label, name: &str) {
        self.line(n.indent(), &format!("[{n}] {name}"));
    }

    pub fn step_output(&self, n: &Label, line: &str) {
        self.line(n.indent() + 1, line);
    }

    pub fn step_end(&self, n: &Label, result: &str, note: &str, d: Duration) {
        let note = if note.is_empty() { String::new() } else { format!(" ({note})") };
        self.line(n.indent(), &format!("[{n}] {}{note}{}", self.paint(result, result), self.dur(d)));
    }

    pub fn step_skip(&self, n: &Label, name: &str, why: &str) {
        self.line(n.indent(), &format!("[{n}] {name}: {} ({why})", self.paint("skipped", "skipped")));
    }

    /// `Note`: a line at the indentation.
    pub fn note(&self, indent: usize, text: &str) {
        self.line(indent, text);
    }

    fn dur(&self, d: Duration) -> String {
        if !self.show_time {
            return String::new();
        }
        format!(" [{:.1}s]", d.as_secs_f64())
    }

    /// `Buffered`: a printer whose lines are written to this one only when [`Printer::flush`] is called.
    pub fn buffered(self: &Arc<Printer>) -> Arc<Printer> {
        Arc::new(Printer {
            sink: Sink::Buffer(Mutex::new(Vec::new()), self.clone()),
            show_time: self.show_time,
            color: self.color,
            masker: self.masker.clone(),
        })
    }

    /// `Flush`: writes what a buffered printer holds to its parent. A printer that is not buffered does nothing.
    pub fn flush(&self) {
        let Sink::Buffer(b, parent) = &self.sink else { return };
        let data = std::mem::take(&mut *b.lock().unwrap_or_else(|e| e.into_inner()));
        if data.is_empty() {
            return;
        }
        parent.write_raw(&data);
    }

    fn write_raw(&self, data: &[u8]) {
        match &self.sink {
            Sink::Out(o) => {
                let mut o = o.lock().unwrap_or_else(|e| e.into_inner());
                let _ = o.write_all(data);
                let _ = o.flush();
            }
            Sink::Buffer(b, _) => b.lock().unwrap_or_else(|e| e.into_inner()).extend_from_slice(data),
        }
    }
}

/// `Masker`: replaces secret values in the output of the steps with `***`.
#[derive(Default)]
pub struct Masker {
    /// Longest first.
    vals: RwLock<Vec<String>>,
}

impl Masker {
    /// `Add`: registers a value to hide. Each line of a multi-line value is hidden on its own, because output is
    /// filtered by line. Empty values and a lone whitespace are ignored.
    pub fn add(&self, v: &str) {
        let mut vals = self.vals.write().unwrap_or_else(|e| e.into_inner());
        for line in v.replace("\r\n", "\n").split('\n') {
            let line = line.trim_end_matches('\r');
            if crate::util::trim_space(line).is_empty() {
                continue;
            }
            if !vals.iter().any(|e| e == line) {
                vals.push(line.to_string());
            }
        }
        // sort.SliceStable by length, longest first
        vals.sort_by_key(|v| std::cmp::Reverse(v.len()));
    }

    /// `Mask`: s with every registered value replaced.
    pub fn mask(&self, s: &str) -> String {
        let vals = self.vals.read().unwrap_or_else(|e| e.into_inner());
        let mut s = s.to_string();
        for v in vals.iter() {
            if s.contains(v.as_str()) {
                s = s.replace(v.as_str(), "***");
            }
        }
        s
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// `TestMasker`.
    #[test]
    fn test_masker() {
        let m = Masker::default();
        m.add("hunter2");
        m.add("multi\nline-secret\n");
        m.add("  ");
        m.add("");
        m.add("hunter2-long");
        for (input, want) in [
            ("pw hunter2 ok", "pw *** ok"),
            ("hunter2-long", "***"),
            ("multi", "***"),
            ("a line-secret b", "a *** b"),
            ("nothing", "nothing"),
            ("hunter2 hunter2-long", "*** ***"),
        ] {
            assert_eq!(m.mask(input), want, "mask({input:?})");
        }
    }

    /// The headers and notes of the runner are masked too: a step's name can hold a secret.
    #[test]
    fn printer_masks_every_line() {
        let m = Arc::new(Masker::default());
        m.add("hunter2");
        let out = Arc::new(Mutex::new(Vec::<u8>::new()));
        let p = Printer::new_masked(out.clone(), false, false, m.clone());
        let n = Label("step 1".into());
        p.step_start(&n, "Deploy hunter2");
        p.step_skip(&n, "Deploy hunter2", "hunter2 is not set");
        p.note(1, "token hunter2");
        let b = p.buffered();
        m.add("added-later");
        b.step_output(&n, "added-later and hunter2");
        b.flush();
        let got = String::from_utf8(out.lock().unwrap().clone()).unwrap();
        assert_eq!(
            got,
            "  [step 1] Deploy ***\n  [step 1] Deploy ***: skipped (*** is not set)\n  token ***\n    *** and ***\n"
        );
    }
}
