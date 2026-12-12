//! A harness in a terminal of its own: the leader of a session and process
//! group, so a stop reaches every command it runs.

use crate::env;
use crate::process::{Signal, kill_group};
use anyhow::{Context, Result};
use std::fs::File;
use std::io::{Read, Write};
use std::os::fd::{AsRawFd, FromRawFd, OwnedFd};
use std::path::Path;
use std::time::Duration;
use tokio::sync::mpsc;

/// Some harnesses lose what comes in larger pieces.
const PIECE: usize = 4096;

pub enum Type {
    Bytes(Vec<u8>),
    Wait(Duration),
}

pub struct Pty {
    pub out: mpsc::Receiver<Vec<u8>>,
    /// It has gone; true when it left without an error.
    pub gone: mpsc::Receiver<bool>,
    input: std::sync::mpsc::Sender<Type>,
    master: File,
    pid: u32,
}

fn size(cols: u16, rows: u16) -> libc::winsize {
    libc::winsize {
        ws_row: rows,
        ws_col: cols,
        ws_xpixel: 0,
        ws_ypixel: 0,
    }
}

fn open(cols: u16, rows: u16) -> std::io::Result<(OwnedFd, OwnedFd)> {
    let (mut m, mut s) = (-1, -1);
    let mut size = size(cols, rows);
    let none = std::ptr::null_mut();
    // macOS takes it as *mut, Linux as *const.
    let size = std::ptr::from_mut(&mut size);
    // SAFETY: every pointer is to a live local, or null where that is allowed.
    let r = unsafe { libc::openpty(&mut m, &mut s, none, std::ptr::null_mut(), size) };
    if r != 0 {
        return Err(std::io::Error::last_os_error());
    }
    // SAFETY: openpty gave us both, and nothing else owns them.
    let pair = unsafe { (OwnedFd::from_raw_fd(m), OwnedFd::from_raw_fd(s)) };
    for fd in [&pair.0, &pair.1] {
        // SAFETY: a flag on a descriptor we own.
        if unsafe { libc::fcntl(fd.as_raw_fd(), libc::F_SETFD, libc::FD_CLOEXEC) } != 0 {
            return Err(std::io::Error::last_os_error());
        }
    }
    Ok(pair)
}

impl Pty {
    pub fn start(bin: &Path, args: &[String], cwd: &Path, cols: u16, rows: u16) -> Result<Self> {
        let (master, slave) = open(cols, rows).context("opening a terminal")?;
        let master = File::from(master);
        let mut cmd = tokio::process::Command::new(bin);
        cmd.args(args)
            .env_clear()
            .envs(env::terminal())
            .current_dir(cwd)
            .stdin(slave.try_clone()?)
            .stdout(slave.try_clone()?)
            .stderr(slave)
            .kill_on_drop(true);
        // SAFETY: setsid and ioctl are safe to call between fork and exec.
        unsafe {
            cmd.pre_exec(|| {
                if libc::setsid() < 0 || libc::ioctl(0, libc::TIOCSCTTY as _, 0) < 0 {
                    return Err(std::io::Error::last_os_error());
                }
                Ok(())
            });
        }
        let child = cmd.spawn();
        // Its copies of the terminal go with it, or reading never ends.
        drop(cmd);
        let mut child = child.with_context(|| format!("starting {}", bin.display()))?;
        let pid = child.id().unwrap_or(0);

        let (tx, out) = mpsc::channel(256);
        let mut from = master.try_clone()?;
        std::thread::spawn(move || {
            let mut buf = [0u8; 32 * 1024];
            while let Ok(n @ 1..) = from.read(&mut buf) {
                if tx.blocking_send(buf[..n].to_vec()).is_err() {
                    return;
                }
            }
        });
        let (input, typed) = std::sync::mpsc::channel::<Type>();
        let mut to = master.try_clone()?;
        std::thread::spawn(move || {
            for t in typed {
                match t {
                    Type::Wait(d) => std::thread::sleep(d),
                    Type::Bytes(b) => {
                        for piece in b.chunks(PIECE) {
                            if to.write_all(piece).is_err() {
                                return;
                            }
                            std::thread::sleep(Duration::from_millis(2));
                        }
                    }
                }
            }
        });
        let (tx, gone) = mpsc::channel(1);
        tokio::spawn(async move {
            let ok = tokio::select! {
                s = child.wait() => s.is_ok_and(|s| s.success()),
                // The session that started it is gone.
                _ = tx.closed() => false,
            };
            // What it left running goes with it.
            kill_group(pid, true, false);
            let _ = child.wait().await;
            let _ = tx.send(ok).await;
        });
        Ok(Self {
            out,
            gone,
            input,
            master,
            pid,
        })
    }

    pub fn write(&self, bytes: &[u8]) {
        let _ = self.input.send(Type::Bytes(bytes.to_vec()));
    }

    pub fn wait(&self, d: Duration) {
        let _ = self.input.send(Type::Wait(d));
    }

    pub fn resize(&self, cols: u16, rows: u16) {
        let size = size(cols, rows);
        // SAFETY: a size for a terminal we own.
        unsafe { libc::ioctl(self.master.as_raw_fd(), libc::TIOCSWINSZ as _, &size) };
    }

    pub fn signal(&self, s: Signal, hard: bool) {
        kill_group(self.pid, hard, s == Signal::Interrupt);
    }
}
