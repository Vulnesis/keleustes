//! One run of a harness: its own process group, the prompt on stdin, its
//! output line by line.

use crate::env;
use anyhow::{Context, Result};
use std::path::Path;
use std::process::Stdio;
use std::time::Duration;
use tokio::io::{AsyncRead, AsyncReadExt, AsyncWriteExt};
use tokio::process::Child;
use tokio::sync::mpsc;
use tokio::time::Instant;

/// A longer line is dropped: a transcript entry is far smaller.
const MAX_LINE: usize = 16 * 1024 * 1024;
const MAX_STDERR: usize = 8 * 1024;
const INTERRUPT_GRACE: Duration = Duration::from_secs(5);
const STOP_GRACE: Duration = Duration::from_secs(3);
/// How long it may take to leave once it has closed its output.
const EXIT_GRACE: Duration = Duration::from_secs(10);

#[derive(Clone, Copy, Debug, PartialEq)]
pub enum Signal {
    Interrupt,
    Stop,
}

#[derive(Debug, PartialEq)]
pub enum Said {
    Line(String),
    /// It has gone, with the end of what it wrote to stderr.
    Gone {
        ok: bool,
        stderr: String,
    },
}

pub struct Process {
    pub said: mpsc::Receiver<Said>,
    /// Dropping it ends the harness's input.
    pub input: Option<mpsc::UnboundedSender<String>>,
    signal: mpsc::UnboundedSender<Signal>,
}

impl Process {
    pub fn start(bin: &Path, args: &[String], cwd: &Path) -> Result<Self> {
        let mut cmd = tokio::process::Command::new(bin);
        cmd.args(args)
            .env_clear()
            .envs(env::clean())
            .current_dir(cwd)
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .stderr(Stdio::piped())
            .kill_on_drop(true);
        #[cfg(unix)]
        cmd.process_group(0);
        let mut child = cmd
            .spawn()
            .with_context(|| format!("starting {}", bin.display()))?;
        let mut stdin = child.stdin.take().context("no stdin")?;
        let (input, mut lines) = mpsc::unbounded_channel::<String>();
        tokio::spawn(async move {
            while let Some(l) = lines.recv().await {
                if stdin.write_all(l.as_bytes()).await.is_err() || stdin.flush().await.is_err() {
                    return;
                }
            }
        });
        let (tx, said) = mpsc::channel(256);
        let (signal, signals) = mpsc::unbounded_channel();
        tokio::spawn(watch(child, tx, signals));
        Ok(Self {
            said,
            input: Some(input),
            signal,
        })
    }

    pub fn signal(&self, s: Signal) {
        let _ = self.signal.send(s);
    }
}

/// Signals the harness's group: the commands it runs are in it too.
pub fn kill_group(pid: u32, hard: bool, interrupt: bool) {
    #[cfg(unix)]
    if pid > 0 {
        let sig = match (hard, interrupt) {
            (true, _) => libc::SIGKILL,
            (_, true) => libc::SIGINT,
            _ => libc::SIGTERM,
        };
        // SAFETY: signalling a process group we created.
        unsafe { libc::kill(-(pid as i32), sig) };
    }
    #[cfg(not(unix))]
    let _ = (pid, hard, interrupt);
}

/// Owns the child to its end. When the session that started it is gone (its
/// `signals` closed), the harness is stopped too.
async fn watch(
    mut child: Child,
    tx: mpsc::Sender<Said>,
    mut signals: mpsc::UnboundedReceiver<Signal>,
) {
    let pid = child.id().unwrap_or(0);
    let errors = tokio::spawn(tail(child.stderr.take()));
    let mut out = child.stdout.take().map(Lines::new);
    let mut kill_at: Option<Instant> = None;
    let mut listening = true;
    while let Some(lines) = out.as_mut() {
        let late = async {
            match kill_at {
                Some(t) => tokio::time::sleep_until(t).await,
                None => std::future::pending().await,
            }
        };
        tokio::select! {
            l = lines.next() => match l {
                Some(l) => {
                    if listening && tx.send(Said::Line(l)).await.is_err() {
                        listening = false;
                        kill_group(pid, false, false);
                        kill_at.get_or_insert(Instant::now() + STOP_GRACE);
                    }
                }
                None => out = None,
            },
            s = signals.recv(), if listening => {
                let interrupt = s == Some(Signal::Interrupt);
                listening = s.is_some();
                kill_group(pid, false, interrupt);
                let grace = if interrupt { INTERRUPT_GRACE } else { STOP_GRACE };
                let at = Instant::now() + grace;
                kill_at = Some(kill_at.map_or(at, |t| t.min(at)));
            }
            _ = late => {
                kill_group(pid, true, false);
                break;
            }
        }
    }
    let done = tokio::time::timeout(EXIT_GRACE, child.wait()).await;
    // What it left running goes with it.
    kill_group(pid, true, false);
    let ok = match done {
        Ok(s) => s.is_ok_and(|s| s.success()),
        Err(_) => {
            let _ = child.kill().await;
            false
        }
    };
    let stderr = tokio::time::timeout(Duration::from_secs(1), errors).await;
    let stderr = stderr.ok().and_then(Result::ok).unwrap_or_default();
    let _ = tx.send(Said::Gone { ok, stderr }).await;
}

async fn tail(from: Option<impl AsyncRead + Unpin>) -> String {
    let Some(mut from) = from else {
        return String::new();
    };
    let mut kept: Vec<u8> = Vec::new();
    let mut buf = [0u8; 4096];
    while let Ok(n @ 1..) = from.read(&mut buf).await {
        kept.extend_from_slice(&buf[..n]);
        let over = kept.len().saturating_sub(MAX_STDERR);
        kept.drain(..over);
    }
    String::from_utf8_lossy(&kept).into_owned()
}

/// Lines of at most [`MAX_LINE`]; `next` may be dropped and called again.
struct Lines<R> {
    from: R,
    buf: Vec<u8>,
    /// How much of `buf` holds no line end.
    seen: usize,
    skipping: bool,
}

impl<R: AsyncRead + Unpin> Lines<R> {
    fn new(from: R) -> Self {
        Self {
            from,
            buf: Vec::new(),
            seen: 0,
            skipping: false,
        }
    }

    async fn next(&mut self) -> Option<String> {
        loop {
            if let Some(i) = self.buf[self.seen..].iter().position(|b| *b == b'\n') {
                let line: Vec<u8> = self.buf.drain(..=self.seen + i).collect();
                self.seen = 0;
                if std::mem::take(&mut self.skipping) || line.len() > MAX_LINE {
                    continue;
                }
                return Some(String::from_utf8_lossy(&line).trim_end().to_string());
            }
            self.seen = self.buf.len();
            if self.seen > MAX_LINE {
                self.buf.clear();
                self.seen = 0;
                self.skipping = true;
            }
            match self.from.read_buf(&mut self.buf).await {
                Ok(1..) => {}
                _ if self.buf.is_empty() || self.skipping => return None,
                _ => {
                    self.seen = 0;
                    let rest = std::mem::take(&mut self.buf);
                    return Some(String::from_utf8_lossy(&rest).trim_end().to_string());
                }
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[tokio::test]
    async fn lines_are_whole_and_bounded() {
        let long = "x".repeat(MAX_LINE + 10);
        let text = format!("one\n{long}\ntwo\nthree");
        let mut l = Lines::new(text.as_bytes());
        let mut got = Vec::new();
        while let Some(x) = l.next().await {
            got.push(x);
        }
        assert_eq!(got, ["one", "two", "three"]);
    }
}
