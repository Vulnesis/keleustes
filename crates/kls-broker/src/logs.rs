//! Every log line the broker produces or reads: its own tracing output, each
//! model server's stdout and stderr, download progress, usage and audit
//! notes. Lines are numbered per source, queued without blocking the
//! writer, shipped to Keleustes with `Broker.Logs`, spilled to disk while
//! the link is down, and kept in a small ring for `log_bundle`.
//!
//! A line's seq is `max(previous + 1, Unix microseconds)`, so it rises across
//! restarts without a state file and Keleustes can store `(node, source,
//! seq)` once.

use std::collections::{HashMap, VecDeque};
use std::io::{BufRead, Write};
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{Arc, Mutex};
use std::time::Duration;

use serde::{Deserialize, Serialize};
use tokio::sync::mpsc;

/// Queue depth before new lines are dropped (and counted).
const QUEUE: usize = 20_000;
/// Ring kept for `log_bundle`.
const RING_BYTES: usize = 2 << 20;
/// Spill file cap while offline.
const SPILL_BYTES: u64 = 50 << 20;
/// Longest line kept.
pub const LINE_MAX: usize = 4096;
pub const BATCH: usize = 1000;

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct Line {
    pub source: String,
    pub seq: u64,
    pub at_ms: i64,
    pub level: String,
    pub text: String,
}

impl Line {
    pub fn to_pb(&self) -> kls_proto::v1::LogLine {
        kls_proto::v1::LogLine {
            source: self.source.clone(),
            seq: self.seq,
            at_ms: self.at_ms,
            level: self.level.clone(),
            text: self.text.clone(),
        }
    }
}

struct Ring {
    lines: VecDeque<Line>,
    bytes: usize,
}

/// The writer side, cheap to clone.
#[derive(Clone)]
pub struct LogHub {
    tx: mpsc::Sender<Line>,
    seqs: Arc<Mutex<HashMap<String, u64>>>,
    ring: Arc<Mutex<Ring>>,
    dropped: Arc<AtomicU64>,
    redact: Arc<Mutex<Vec<String>>>,
}

/// The reader side, owned by the uploader.
pub struct LogQueue {
    rx: mpsc::Receiver<Line>,
    spill: PathBuf,
    pending: VecDeque<Line>,
}

fn micros() -> u64 {
    std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map(|d| d.as_micros() as u64)
        .unwrap_or(0)
}

/// Drops terminal escapes and control characters (tabs kept) and caps the
/// line. Keleustes scrubs again before storing.
pub fn clean(s: &str) -> String {
    let mut out = String::with_capacity(s.len().min(LINE_MAX));
    let mut it = s.chars().peekable();
    while let Some(c) = it.next() {
        if c == '\u{1b}' {
            if it.peek() == Some(&'[') {
                it.next();
                for d in it.by_ref() {
                    if ('@'..='~').contains(&d) {
                        break;
                    }
                }
            } else {
                it.next();
            }
            continue;
        }
        if c == '\r' {
            // Progress bars redraw with \r: keep the last frame only.
            out.clear();
            continue;
        }
        if c.is_control() && c != '\t' {
            continue;
        }
        if out.len() + c.len_utf8() > LINE_MAX {
            break;
        }
        out.push(c);
    }
    out.trim_end().to_string()
}

/// The level a model server's line reads as.
pub fn level_of(text: &str) -> &'static str {
    let l = text.to_ascii_lowercase();
    if l.contains("error") || l.contains("traceback") || l.contains("fatal") || l.contains("panic")
    {
        "error"
    } else if l.contains("warn") {
        "warn"
    } else if l.contains("debug") {
        "debug"
    } else {
        "info"
    }
}

impl LogHub {
    pub fn new(spill_dir: &Path) -> (LogHub, LogQueue) {
        let (tx, rx) = mpsc::channel(QUEUE);
        let _ = std::fs::create_dir_all(spill_dir);
        (
            LogHub {
                tx,
                seqs: Arc::default(),
                ring: Arc::new(Mutex::new(Ring {
                    lines: VecDeque::new(),
                    bytes: 0,
                })),
                dropped: Arc::default(),
                redact: Arc::default(),
            },
            LogQueue {
                rx,
                spill: spill_dir.join("spill.jsonl"),
                pending: VecDeque::new(),
            },
        )
    }

    /// Strings replaced by `[redacted]` in every later line (a granted
    /// HF_TOKEN while a pull runs).
    pub fn redact(&self, secret: &str) {
        if secret.len() >= 8 {
            self.redact.lock().unwrap().push(secret.to_string());
        }
    }

    pub fn unredact(&self, secret: &str) {
        self.redact.lock().unwrap().retain(|s| s != secret);
    }

    /// Queues a line. Never blocks: a full queue drops the line and counts it.
    pub fn push(&self, source: &str, level: &str, text: &str) {
        let mut text = clean(text);
        if text.is_empty() {
            return;
        }
        for s in self.redact.lock().unwrap().iter() {
            if text.contains(s.as_str()) {
                text = text.replace(s.as_str(), "[redacted]");
            }
        }
        let seq = {
            let mut seqs = self.seqs.lock().unwrap();
            let e = seqs.entry(source.to_string()).or_insert(0);
            *e = (*e + 1).max(micros());
            *e
        };
        let line = Line {
            source: source.to_string(),
            seq,
            at_ms: crate::nonce::now_ms(),
            level: level.to_string(),
            text,
        };
        {
            let mut r = self.ring.lock().unwrap();
            r.bytes += line.text.len();
            r.lines.push_back(line.clone());
            while r.bytes > RING_BYTES {
                match r.lines.pop_front() {
                    Some(l) => r.bytes -= l.text.len(),
                    None => break,
                }
            }
        }
        if self.tx.try_send(line).is_err() {
            self.dropped.fetch_add(1, Ordering::Relaxed);
        }
    }

    pub fn info(&self, source: &str, text: &str) {
        self.push(source, "info", text);
    }

    /// Lines dropped because the queue was full, since the last call.
    pub fn take_dropped(&self) -> u64 {
        self.dropped.swap(0, Ordering::Relaxed)
    }

    /// The newest lines of `source` (prefix match; empty means all).
    pub fn tail(&self, source: &str, max: usize) -> Vec<Line> {
        let r = self.ring.lock().unwrap();
        let mut out: Vec<Line> = r
            .lines
            .iter()
            .rev()
            .filter(|l| l.source.starts_with(source))
            .take(max)
            .cloned()
            .collect();
        out.reverse();
        out
    }

    /// A `tracing` writer that copies the broker's own log lines here.
    pub fn tracing_writer(&self) -> TracingWriter {
        TracingWriter {
            hub: self.clone(),
            buf: Vec::new(),
        }
    }
}

impl LogQueue {
    /// The next batch: spilled lines first, then queued ones. Waits up to
    /// `wait` for the first queued line; empty when none came.
    pub async fn next_batch(&mut self, wait: Duration) -> Vec<Line> {
        if self.pending.is_empty() {
            self.load_spill();
        }
        if self.pending.is_empty() {
            match tokio::time::timeout(wait, self.rx.recv()).await {
                Ok(Some(l)) => self.pending.push_back(l),
                Ok(None) | Err(_) => return Vec::new(),
            }
        }
        while self.pending.len() < BATCH {
            match self.rx.try_recv() {
                Ok(l) => self.pending.push_back(l),
                Err(_) => break,
            }
        }
        let n = self.pending.len().min(BATCH);
        self.pending.drain(..n).collect()
    }

    /// Keeps lines that could not be sent for the next connection.
    pub fn spill(&self, lines: &[Line]) {
        let size = std::fs::metadata(&self.spill).map(|m| m.len()).unwrap_or(0);
        if size > SPILL_BYTES {
            return;
        }
        let Ok(mut f) = std::fs::OpenOptions::new()
            .create(true)
            .append(true)
            .open(&self.spill)
        else {
            return;
        };
        for l in lines {
            if let Ok(s) = serde_json::to_string(l) {
                let _ = writeln!(f, "{s}");
            }
        }
    }

    /// Drains whatever is queued straight to the spill file (the link is down).
    pub fn spill_queued(&mut self) {
        let mut lines: Vec<Line> = self.pending.drain(..).collect();
        while let Ok(l) = self.rx.try_recv() {
            lines.push(l);
        }
        if !lines.is_empty() {
            self.spill(&lines);
        }
    }

    fn load_spill(&mut self) {
        let Ok(f) = std::fs::File::open(&self.spill) else {
            return;
        };
        for line in std::io::BufReader::new(f).lines().map_while(Result::ok) {
            if let Ok(l) = serde_json::from_str::<Line>(&line) {
                self.pending.push_back(l);
            }
        }
        let _ = std::fs::remove_file(&self.spill);
    }
}

/// See [`LogHub::tracing_writer`].
pub struct TracingWriter {
    hub: LogHub,
    buf: Vec<u8>,
}

impl Write for TracingWriter {
    fn write(&mut self, b: &[u8]) -> std::io::Result<usize> {
        let _ = std::io::stderr().write_all(b);
        self.buf.extend_from_slice(b);
        while let Some(i) = self.buf.iter().position(|c| *c == b'\n') {
            let line: Vec<u8> = self.buf.drain(..=i).collect();
            let text = String::from_utf8_lossy(&line);
            let level = if text.contains(" ERROR ") {
                "error"
            } else if text.contains(" WARN ") {
                "warn"
            } else if text.contains(" DEBUG ") || text.contains(" TRACE ") {
                "debug"
            } else {
                "info"
            };
            self.hub.push("broker", level, &text);
        }
        Ok(b.len())
    }

    fn flush(&mut self) -> std::io::Result<()> {
        Ok(())
    }
}

impl<'a> tracing_subscriber::fmt::MakeWriter<'a> for LogHub {
    type Writer = TracingWriter;
    fn make_writer(&'a self) -> TracingWriter {
        self.tracing_writer()
    }
}

/// belai's `localinfer.ClassifyLog`: what a failed server's output says.
pub fn classify(output: &str) -> &'static str {
    let l = output.to_ascii_lowercase();
    let has = |xs: &[&str]| xs.iter().any(|x| l.contains(x));
    if has(&[
        "unknown model architecture",
        "unsupported model architecture",
        "is not supported by this version",
    ]) {
        "upgrade"
    } else if has(&[
        "invalid magic",
        "failed to read magic",
        "tensor data is not within",
        "gguf_init_from_file",
    ]) {
        "corrupt"
    } else if has(&[
        "failed to allocate",
        "out of memory",
        "cannot allocate memory",
        "torch.outofmemoryerror",
        "no available memory for the cache blocks",
        "insufficient memory",
    ]) {
        "oom"
    } else if has(&[
        "cuda error",
        "ggml_vulkan",
        "vk::",
        "ggml_metal",
        "hip error",
        "no cuda gpus are available",
        "hiperrornobinaryforgpu",
    ]) {
        "gpu"
    } else if has(&[
        "address already in use",
        "eaddrinuse",
        "couldn't bind",
        "failed to bind",
    ]) {
        "port"
    } else if has(&["failed to load model", "error loading model"]) {
        "corrupt"
    } else {
        "exit"
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn lines_are_cleaned_numbered_and_never_block() {
        let dir = tempfile::tempdir().unwrap();
        let (hub, mut q) = LogHub::new(dir.path());
        hub.push("server:g", "info", "\x1b[32mloading\x1b[0m 10%\r20%\r30%");
        hub.push("server:g", "info", "");
        hub.push("broker", "info", "up");
        let rt = tokio::runtime::Builder::new_current_thread()
            .enable_time()
            .build()
            .unwrap();
        let b = rt.block_on(q.next_batch(Duration::from_millis(10)));
        assert_eq!(b.len(), 2);
        assert_eq!(b[0].text, "30%");
        assert!(b[0].seq > 1_600_000_000_000_000);
        hub.push("server:g", "info", "next");
        let b2 = rt.block_on(q.next_batch(Duration::from_millis(10)));
        assert!(b2[0].seq > b[0].seq);
        for _ in 0..QUEUE + 5 {
            hub.push("x", "info", "y");
        }
        assert_eq!(hub.take_dropped(), 5);
        assert_eq!(hub.tail("server:", 10).len(), 2);
    }

    #[test]
    fn spilled_lines_come_back_first() {
        let dir = tempfile::tempdir().unwrap();
        let (hub, mut q) = LogHub::new(dir.path());
        hub.push("broker", "info", "a");
        hub.push("broker", "info", "b");
        q.spill_queued();
        hub.push("broker", "info", "c");
        let rt = tokio::runtime::Builder::new_current_thread()
            .enable_time()
            .build()
            .unwrap();
        let b = rt.block_on(q.next_batch(Duration::from_millis(10)));
        assert_eq!(
            b.iter().map(|l| l.text.as_str()).collect::<Vec<_>>(),
            ["a", "b", "c"]
        );
        assert!(!dir.path().join("spill.jsonl").exists());
    }

    #[test]
    fn redaction_and_classes() {
        let dir = tempfile::tempdir().unwrap();
        let (hub, _q) = LogHub::new(dir.path());
        hub.redact("hf_abcdefghijklmnop");
        hub.push("download", "info", "token hf_abcdefghijklmnop used");
        assert_eq!(hub.tail("download", 1)[0].text, "token [redacted] used");
        assert_eq!(
            classify("torch.OutOfMemoryError: CUDA out of memory"),
            "oom"
        );
        assert_eq!(classify("ggml_vulkan: device lost"), "gpu");
        assert_eq!(classify("error: couldn't bind HTTP server socket"), "port");
        assert_eq!(
            classify("llama_model_load: error loading model: unknown model architecture: 'gemma9'"),
            "upgrade"
        );
        assert_eq!(classify("bye"), "exit");
        assert_eq!(level_of("WARNING 12-05 x"), "warn");
    }
}
