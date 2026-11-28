//! JSON-lines output: one object per line, written and flushed immediately.

use std::fmt::Write as _;
use std::fs::File;
use std::io::Write as _;
use std::sync::{Mutex, OnceLock};
use std::time::Instant;

static START: OnceLock<Instant> = OnceLock::new();
static OUT: Mutex<Option<File>> = Mutex::new(None);

/// Opens (appends to) the output file and starts the clock.
pub fn init(path: &str) -> std::io::Result<()> {
    START.get_or_init(Instant::now);
    let f = std::fs::OpenOptions::new().create(true).append(true).open(path)?;
    *OUT.lock().unwrap_or_else(|e| e.into_inner()) = Some(f);
    Ok(())
}

/// Milliseconds since start.
pub fn t_ms() -> f64 {
    START.get().map_or(0.0, |s| s.elapsed().as_secs_f64() * 1000.0)
}

/// `0x8007000c`-style text for an HRESULT.
pub fn hr(v: i32) -> String {
    format!("{:#010x}", v as u32)
}

fn push_str(buf: &mut String, s: &str) {
    buf.push('"');
    for c in s.chars() {
        match c {
            '"' => buf.push_str("\\\""),
            '\\' => buf.push_str("\\\\"),
            '\n' => buf.push_str("\\n"),
            '\r' => buf.push_str("\\r"),
            '\t' => buf.push_str("\\t"),
            c if (c as u32) < 0x20 || c == '\u{2028}' || c == '\u{2029}' => {
                let _ = write!(buf, "\\u{:04x}", c as u32);
            }
            c => buf.push(c),
        }
    }
    buf.push('"');
}

/// One record: `{"t_ms":..,"src":..,...}`. Built by value, written by `emit`.
pub struct Rec {
    buf: String,
}

impl Rec {
    pub fn new(src: &str) -> Rec {
        let mut buf = String::with_capacity(192);
        let _ = write!(buf, "{{\"t_ms\":{:.1},\"src\":", t_ms());
        push_str(&mut buf, src);
        Rec { buf }
    }

    fn key(&mut self, k: &str) {
        self.buf.push(',');
        push_str(&mut self.buf, k);
        self.buf.push(':');
    }

    pub fn str(mut self, k: &str, v: &str) -> Rec {
        self.key(k);
        push_str(&mut self.buf, v);
        self
    }

    pub fn int(mut self, k: &str, v: i64) -> Rec {
        self.key(k);
        let _ = write!(self.buf, "{v}");
        self
    }

    pub fn uint(mut self, k: &str, v: u64) -> Rec {
        self.key(k);
        let _ = write!(self.buf, "{v}");
        self
    }

    pub fn boolean(mut self, k: &str, v: bool) -> Rec {
        self.key(k);
        self.buf.push_str(if v { "true" } else { "false" });
        self
    }

    /// Optional string: `null` when None.
    pub fn opt_str(mut self, k: &str, v: Option<&str>) -> Rec {
        self.key(k);
        match v {
            Some(s) => push_str(&mut self.buf, s),
            None => self.buf.push_str("null"),
        }
        self
    }

    /// Array of unsigned integers.
    pub fn uints(mut self, k: &str, v: &[u64]) -> Rec {
        self.key(k);
        self.buf.push('[');
        for (i, x) in v.iter().enumerate() {
            if i > 0 {
                self.buf.push(',');
            }
            let _ = write!(self.buf, "{x}");
        }
        self.buf.push(']');
        self
    }

    pub fn emit(mut self) {
        self.buf.push_str("}\n");
        let mut g = OUT.lock().unwrap_or_else(|e| e.into_inner());
        if let Some(f) = g.as_mut() {
            let _ = f.write_all(self.buf.as_bytes());
            let _ = f.flush();
        }
    }
}
