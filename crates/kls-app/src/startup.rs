//! What to do when the node port is taken at start.
//!
//! Without a window (`--headless`) the process exits with a message that
//! names the program holding the port. With a window, a small window says
//! what is wrong and offers the fixes as buttons: stop the other Keleustes,
//! move this one to a free port, try again, copy the details, or quit. Once
//! the port is free the window closes and start-up goes on as usual.

use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

use kls_core::Core;

/// The program listening on the port, when it can be found.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Holder {
    pub pid: u32,
    /// The short process name (`comm` on Linux).
    pub name: String,
    /// The full command line, for the details.
    pub cmdline: String,
    /// The program's binary was replaced after it started (an upgrade).
    pub outdated: bool,
}

impl Holder {
    pub fn is_keleustes(&self) -> bool {
        self.name.starts_with("keleustes")
            || self
                .cmdline
                .split_whitespace()
                .next()
                .and_then(|a| std::path::Path::new(a).file_name())
                .and_then(|n| n.to_str())
                .is_some_and(|n| n.starts_with("keleustes"))
    }

    pub fn headless(&self) -> bool {
        self.cmdline.split_whitespace().any(|a| a == "--headless")
    }

    /// "the Keleustes running without a window (pid 42)" or "nginx (pid 42)".
    pub fn describe(&self) -> String {
        if self.is_keleustes() {
            let how = if self.headless() {
                "running without a window (started with --headless)"
            } else {
                "already running"
            };
            format!("another Keleustes {how}, pid {}", self.pid)
        } else {
            format!("{} (pid {})", self.name, self.pid)
        }
    }
}

/// The port of a `HOST:PORT` listen address (`[::]:7443` too).
pub fn port_of(listen: &str) -> Option<u16> {
    listen.rsplit_once(':')?.1.parse().ok()
}

/// The host part of a listen address, kept when moving to another port.
fn host_of(listen: &str) -> &str {
    listen.rsplit_once(':').map(|(h, _)| h).unwrap_or("0.0.0.0")
}

/// Whether the address can be listened on now.
pub fn probe(listen: &str) -> std::io::Result<()> {
    std::net::TcpListener::bind(listen).map(drop)
}

/// The first port after `from` that this machine can listen on.
pub fn free_port_after(listen: &str, from: u16) -> Option<u16> {
    let host = host_of(listen);
    (from.saturating_add(1)..=from.saturating_add(200))
        .find(|p| probe(&format!("{host}:{p}")).is_ok())
}

/// The program listening on TCP `port`, if this user can see it.
pub fn holder(port: u16) -> Option<Holder> {
    #[cfg(target_os = "linux")]
    {
        linux::holder(port)
    }
    #[cfg(target_os = "macos")]
    {
        macos::holder(port)
    }
    #[cfg(not(any(target_os = "linux", target_os = "macos")))]
    {
        let _ = port;
        None
    }
}

/// The command a person runs to see what holds the port themselves.
pub fn inspect_command(port: u16) -> String {
    if cfg!(target_os = "linux") {
        format!("ss -ltnp 'sport = :{port}'")
    } else if cfg!(target_os = "macos") {
        format!("lsof -nP -iTCP:{port} -sTCP:LISTEN")
    } else {
        format!("netstat -ano | findstr :{port}")
    }
}

/// The error for `--headless`, which has no window to ask in.
pub fn headless_message(listen: &str, err: &std::io::Error) -> String {
    let port = port_of(listen).unwrap_or(0);
    let who = match holder(port) {
        Some(h) if h.is_keleustes() => format!(
            "{} holds it; stop it (kill {}) or change this one's port",
            h.describe(),
            h.pid
        ),
        Some(h) => format!("{} holds it", h.describe()),
        None => format!("see what holds it with: {}", inspect_command(port)),
    };
    format!(
        "cannot listen for nodes on {listen}: {err}. {who}. Change the port with: keleustes config node.listen_addr HOST:PORT"
    )
}

#[cfg(target_os = "linux")]
mod linux {
    use super::Holder;

    /// Socket inodes listening on `port`, from /proc/net/tcp and tcp6.
    pub(super) fn listening_inodes(table: &str, port: u16) -> Vec<u64> {
        table
            .lines()
            .skip(1)
            .filter_map(|l| {
                let f: Vec<&str> = l.split_whitespace().collect();
                // sl local rem st tx:rx tr:when retrnsmt uid timeout inode
                let local = f.get(1)?;
                let state = f.get(3)?;
                let p = u16::from_str_radix(local.rsplit_once(':')?.1, 16).ok()?;
                (p == port && *state == "0A").then(|| f.get(9)?.parse().ok())?
            })
            .filter(|i| *i != 0)
            .collect()
    }

    pub(super) fn holder(port: u16) -> Option<Holder> {
        let mut inodes = Vec::new();
        for t in ["/proc/net/tcp", "/proc/net/tcp6"] {
            if let Ok(s) = std::fs::read_to_string(t) {
                inodes.extend(listening_inodes(&s, port));
            }
        }
        if inodes.is_empty() {
            return None;
        }
        let wanted: Vec<String> = inodes.iter().map(|i| format!("socket:[{i}]")).collect();
        for e in std::fs::read_dir("/proc").ok()?.flatten() {
            let Some(pid) = e.file_name().to_str().and_then(|s| s.parse::<u32>().ok()) else {
                continue;
            };
            // Other users' fds are unreadable: those stay unknown.
            let Ok(fds) = std::fs::read_dir(e.path().join("fd")) else {
                continue;
            };
            let found = fds.flatten().any(|fd| {
                std::fs::read_link(fd.path())
                    .is_ok_and(|t| wanted.iter().any(|w| t.as_os_str() == w.as_str()))
            });
            if !found {
                continue;
            }
            let name = std::fs::read_to_string(e.path().join("comm"))
                .map(|s| s.trim().to_string())
                .unwrap_or_default();
            let cmdline = std::fs::read(e.path().join("cmdline"))
                .map(|b| {
                    String::from_utf8_lossy(&b)
                        .split('\0')
                        .filter(|s| !s.is_empty())
                        .collect::<Vec<_>>()
                        .join(" ")
                })
                .unwrap_or_default();
            let outdated = std::fs::read_link(e.path().join("exe"))
                .is_ok_and(|p| p.to_string_lossy().ends_with(" (deleted)"));
            return Some(Holder {
                pid,
                name,
                cmdline,
                outdated,
            });
        }
        None
    }
}

#[cfg(target_os = "macos")]
mod macos {
    use super::Holder;

    pub(super) fn holder(port: u16) -> Option<Holder> {
        let out = std::process::Command::new("lsof")
            .args(["-nP", &format!("-iTCP:{port}"), "-sTCP:LISTEN", "-Fpc"])
            .output()
            .ok()?;
        let text = String::from_utf8_lossy(&out.stdout);
        let pid: u32 = text
            .lines()
            .find_map(|l| l.strip_prefix('p')?.parse().ok())?;
        let name = text
            .lines()
            .find_map(|l| l.strip_prefix('c'))
            .unwrap_or("")
            .to_string();
        let cmdline = std::process::Command::new("ps")
            .args(["-o", "command=", "-p", &pid.to_string()])
            .output()
            .map(|o| String::from_utf8_lossy(&o.stdout).trim().to_string())
            .unwrap_or_default();
        Some(Holder {
            pid,
            name,
            cmdline,
            outdated: false,
        })
    }
}

/// Asks a process to stop (`force`: at once).
fn signal_stop(pid: u32, force: bool) -> std::io::Result<()> {
    let status = if cfg!(windows) {
        let mut c = std::process::Command::new("taskkill");
        c.args(["/PID", &pid.to_string()]);
        if force {
            c.arg("/F");
        }
        c.status()?
    } else {
        std::process::Command::new("kill")
            .args([if force { "-KILL" } else { "-TERM" }, &pid.to_string()])
            .status()?
    };
    if status.success() {
        Ok(())
    } else {
        Err(std::io::Error::other(format!("could not signal pid {pid}")))
    }
}

/// What came of asking the holder to stop.
#[derive(Debug, PartialEq, Eq)]
enum Stopped {
    /// The port is free now.
    Freed,
    /// The signal could not be sent (another user's process, or gone).
    SignalFailed(String),
    /// Signalled, but the port was still taken when the wait ran out.
    StillHeld,
}

/// Signals `pid` and waits up to `wait` for `listen` to come free, calling
/// `tick` while it waits (to repaint the window).
fn stop_and_wait(pid: u32, listen: &str, force: bool, wait: Duration, tick: impl Fn()) -> Stopped {
    if let Err(e) = signal_stop(pid, force) {
        return Stopped::SignalFailed(e.to_string());
    }
    let started = Instant::now();
    while started.elapsed() < wait {
        if probe(listen).is_ok() {
            return Stopped::Freed;
        }
        std::thread::sleep(Duration::from_millis(250));
        tick();
    }
    if probe(listen).is_ok() {
        Stopped::Freed
    } else {
        Stopped::StillHeld
    }
}

/// How often the window checks whether the port came free by itself.
const RECHECK_EVERY: Duration = Duration::from_millis(1500);

/// How start-up goes on after the window.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Outcome {
    /// The port is free (or a free one was chosen): start.
    Start,
    Quit,
}

#[derive(Clone, Debug, Default)]
enum Busy {
    #[default]
    Idle,
    Stopping {
        pid: u32,
        since: Instant,
    },
    Failed(String),
}

struct Shared {
    listen: String,
    holder: Option<Holder>,
    error: String,
    busy: Busy,
    /// The stop request went unanswered: offer to force it.
    offer_force: bool,
    outcome: Option<Outcome>,
}

/// How long a stopped Keleustes gets to let go of the port.
const STOP_WAIT: Duration = Duration::from_secs(10);

struct ConflictApp {
    shared: Arc<Mutex<Shared>>,
    core: Core,
    rt: tokio::runtime::Handle,
    suggested: Option<u16>,
    copied_at: Option<Instant>,
    last_check: Instant,
}

impl ConflictApp {
    fn recheck(&mut self) {
        let mut s = self.shared.lock().unwrap();
        match probe(&s.listen) {
            Ok(()) => s.outcome = Some(Outcome::Start),
            Err(e) => {
                s.error = e.to_string();
                s.holder = port_of(&s.listen).and_then(holder);
                s.busy = Busy::Failed(
                    "Still in use. Free it first, or choose another option below.".into(),
                );
            }
        }
        drop(s);
        self.suggest();
    }

    fn suggest(&mut self) {
        let s = self.shared.lock().unwrap();
        self.suggested = port_of(&s.listen).and_then(|p| free_port_after(&s.listen, p));
    }

    fn stop_other(&self, ctx: &egui::Context, pid: u32, force: bool) {
        let shared = self.shared.clone();
        let ctx = ctx.clone();
        {
            let mut s = shared.lock().unwrap();
            s.offer_force = false;
            s.busy = Busy::Stopping {
                pid,
                since: Instant::now(),
            };
        }
        std::thread::spawn(move || {
            let listen = shared.lock().unwrap().listen.clone();
            let result = stop_and_wait(pid, &listen, force, STOP_WAIT, || ctx.request_repaint());
            let mut s = shared.lock().unwrap();
            match result {
                Stopped::Freed => s.outcome = Some(Outcome::Start),
                Stopped::SignalFailed(e) => {
                    s.busy = Busy::Failed(format!(
                        "Could not stop it: {e}. It may belong to another user; stop it there, then click Try again."
                    ))
                }
                Stopped::StillHeld => {
                    s.offer_force = !force;
                    s.busy = Busy::Failed(if force {
                        "It was stopped but the port is still taken; something else may hold it now. Click Try again.".into()
                    } else {
                        format!(
                            "It did not stop within {} seconds (it may be finishing work).",
                            STOP_WAIT.as_secs()
                        )
                    });
                }
            }
            drop(s);
            ctx.request_repaint();
        });
    }

    fn use_port(&self, port: u16) {
        let listen = {
            let s = self.shared.lock().unwrap();
            format!("{}:{port}", host_of(&s.listen))
        };
        let core = self.core.clone();
        let saved = self.rt.block_on(async {
            core.store()
                .set_setting(kls_core::settings::LISTEN_ADDR, &listen)
                .await
        });
        let mut s = self.shared.lock().unwrap();
        match saved {
            Ok(()) => {
                s.listen = listen;
                s.outcome = Some(Outcome::Start);
            }
            Err(e) => s.busy = Busy::Failed(format!("Could not save the new port: {e:#}")),
        }
    }

    fn details(&self) -> String {
        let s = self.shared.lock().unwrap();
        let port = port_of(&s.listen).unwrap_or(0);
        let mut d = format!(
            "Keleustes {} could not listen for hosts on {}: {}\n",
            env!("CARGO_PKG_VERSION"),
            s.listen,
            s.error
        );
        match &s.holder {
            Some(h) => {
                d.push_str(&format!("Held by: {} — {}\n", h.describe(), h.cmdline));
                if h.outdated {
                    d.push_str("That program's binary was replaced after it started.\n");
                }
            }
            None => d.push_str("Held by: unknown (another user's program or a system service)\n"),
        }
        d.push_str(&format!("Check: {}\n", inspect_command(port)));
        d.push_str("Change the port: keleustes config node.listen_addr HOST:PORT\n");
        d
    }
}

impl eframe::App for ConflictApp {
    fn ui(&mut self, root: &mut egui::Ui, _frame: &mut eframe::Frame) {
        let ctx = &root.ctx().clone();
        if self.shared.lock().unwrap().outcome.is_some() {
            ctx.send_viewport_cmd(egui::ViewportCommand::Close);
            return;
        }
        let pal = kls_ui::theme::palette(ctx);
        let (listen, holder, busy, offer_force) = {
            let s = self.shared.lock().unwrap();
            (
                s.listen.clone(),
                s.holder.clone(),
                s.busy.clone(),
                s.offer_force,
            )
        };
        let port = port_of(&listen).unwrap_or(0);
        let stopping = matches!(busy, Busy::Stopping { .. });
        // Freed some other way (stopped from a terminal, say): go on.
        if !stopping && self.last_check.elapsed() >= RECHECK_EVERY {
            self.last_check = Instant::now();
            if probe(&listen).is_ok() {
                self.shared.lock().unwrap().outcome = Some(Outcome::Start);
                ctx.request_repaint();
                return;
            }
        }
        ctx.request_repaint_after(RECHECK_EVERY);

        egui::CentralPanel::default()
            .frame(
                egui::Frame::new()
                    .fill(pal.bg)
                    .inner_margin(egui::Margin::symmetric(24, 18)),
            )
            .show(root, |ui| {
            ui.add_space(8.0);
            kls_ui::theme::eyebrow(ui, "Keleustes can't start yet");
            let title = match &holder {
                Some(h) if h.is_keleustes() => "Another Keleustes is already running".to_string(),
                Some(h) => format!("Port {port} is in use by {}", h.name),
                None => format!("Port {port} is already in use"),
            };
            ui.heading(egui::RichText::new(title).strong());
            ui.add_space(6.0);

            let why = match &holder {
                Some(h) if h.is_keleustes() => {
                    let mut w = format!(
                        "Keleustes listens on port {port} so hosts can connect to it, and only one program can use that port. It is held by {}.",
                        h.describe()
                    );
                    if h.outdated {
                        w.push_str(" That copy is an older version: Keleustes was upgraded after it started.");
                    }
                    w
                }
                Some(h) => format!(
                    "Keleustes listens on port {port} so hosts can connect to it, and only one program can use that port. It is held by {}.",
                    h.describe()
                ),
                None => format!(
                    "Keleustes listens on port {port} so hosts can connect to it, and only one program can use that port. The program holding it is not visible to Keleustes (it belongs to another user or is a system service)."
                ),
            };
            ui.label(why);
            ui.add_space(10.0);

            ui.label(egui::RichText::new("What you can do").strong());
            ui.add_space(4.0);

            let enabled = !stopping;
            // 1. Stop the other Keleustes (only offered for Keleustes).
            if let Some(h) = holder.as_ref().filter(|h| h.is_keleustes()) {
                ui.add_enabled_ui(enabled, |ui| {
                    if kls_ui::theme::primary_button(ui, "Stop the other Keleustes and open here")
                        .clicked()
                    {
                        self.stop_other(ctx, h.pid, false);
                    }
                });
                ui.label(
                    egui::RichText::new(
                        "Asks it to shut down cleanly, waits for the port, then opens this window.",
                    )
                    .color(pal.muted)
                    .small(),
                );
                if offer_force {
                    ui.add_space(4.0);
                    ui.add_enabled_ui(enabled, |ui| {
                        if ui
                            .button(egui::RichText::new("Force it to stop").color(pal.red))
                            .clicked()
                        {
                            self.stop_other(ctx, h.pid, true);
                        }
                    });
                    ui.label(
                        egui::RichText::new("Ends it at once; work it was doing is cut off.")
                            .color(pal.muted)
                            .small(),
                    );
                }
                ui.add_space(8.0);
            }

            // 2. Move this Keleustes to a free port.
            if let Some(p) = self.suggested {
                let label = format!("Use port {p} instead");
                let clicked = ui
                    .add_enabled_ui(enabled, |ui| {
                        if holder.as_ref().is_some_and(|h| h.is_keleustes()) {
                            ui.button(label).clicked()
                        } else {
                            kls_ui::theme::primary_button(ui, &label).clicked()
                        }
                    })
                    .inner;
                if clicked {
                    self.use_port(p);
                }
                ui.label(
                    egui::RichText::new(format!(
                        "Saves node.listen_addr as {}:{p}. Hosts that connect to this machine on port {port} must be pointed at the new port.",
                        host_of(&listen)
                    ))
                    .color(pal.muted)
                    .small(),
                );
                ui.add_space(8.0);
            }

            // 3. Free it yourself, then try again.
            ui.horizontal(|ui| {
                ui.add_enabled_ui(enabled, |ui| {
                    if ui.button("Try again").clicked() {
                        self.recheck();
                    }
                });
                ui.label(
                    egui::RichText::new("Keleustes opens by itself once the port is free. To see what holds it:")
                        .color(pal.muted)
                        .small(),
                );
            });
            ui.add(
                egui::Label::new(egui::RichText::new(inspect_command(port)).monospace().small())
                    .selectable(true),
            );
            ui.add_space(10.0);

            match &busy {
                Busy::Stopping { pid, since } => {
                    ui.horizontal(|ui| {
                        ui.spinner();
                        ui.label(format!(
                            "Waiting for pid {pid} to stop… {}s",
                            since.elapsed().as_secs()
                        ));
                    });
                    ctx.request_repaint_after(Duration::from_millis(250));
                }
                Busy::Failed(msg) => {
                    ui.colored_label(pal.amber, msg);
                }
                Busy::Idle => {}
            }

            ui.add_space(6.0);
            ui.separator();
            ui.horizontal(|ui| {
                if ui.button("Copy details").clicked() {
                    ctx.copy_text(self.details());
                    self.copied_at = Some(Instant::now());
                }
                if self
                    .copied_at
                    .is_some_and(|t| t.elapsed() < Duration::from_secs(3))
                {
                    ui.label(egui::RichText::new("Copied").color(pal.green).small());
                    ctx.request_repaint_after(Duration::from_millis(500));
                }
                ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                    if ui.button("Quit").clicked() {
                        self.shared.lock().unwrap().outcome = Some(Outcome::Quit);
                    }
                });
            });
        });
    }
}

/// Shows the window and returns once the port is usable (`Start`) or the
/// person quits. Closing the window counts as quitting.
pub fn resolve_in_window(
    rt: &tokio::runtime::Runtime,
    core: &Core,
    listen: &str,
    err: &std::io::Error,
) -> anyhow::Result<Outcome> {
    let port = port_of(listen).unwrap_or(0);
    let shared = Arc::new(Mutex::new(Shared {
        listen: listen.to_string(),
        holder: holder(port),
        error: err.to_string(),
        busy: Busy::Idle,
        offer_force: false,
        outcome: None,
    }));
    let options = eframe::NativeOptions {
        viewport: egui::ViewportBuilder::default()
            .with_title("Keleustes")
            .with_app_id("keleustes")
            .with_inner_size([560.0, 400.0])
            .with_min_inner_size([480.0, 380.0])
            .with_icon(Arc::new(kls_ui::brand::window_icon())),
        ..Default::default()
    };
    let app_shared = shared.clone();
    let core = core.clone();
    let handle = rt.handle().clone();
    eframe::run_native(
        "Keleustes",
        options,
        Box::new(move |cc| {
            kls_ui::theme::apply(&cc.egui_ctx, kls_ui::theme::Mode::System);
            let mut app = ConflictApp {
                shared: app_shared,
                core,
                rt: handle,
                suggested: None,
                copied_at: None,
                last_check: Instant::now(),
            };
            app.suggest();
            Ok(Box::new(app))
        }),
    )
    .map_err(|e| anyhow::anyhow!("window: {e}"))?;
    let outcome = shared.lock().unwrap().outcome.clone();
    Ok(outcome.unwrap_or(Outcome::Quit))
}

#[cfg(test)]
mod tests {
    use super::*;

    fn h(name: &str, cmdline: &str) -> Holder {
        Holder {
            pid: 42,
            name: name.into(),
            cmdline: cmdline.into(),
            outdated: false,
        }
    }

    #[test]
    fn ports_parse_from_v4_and_v6_addresses() {
        assert_eq!(port_of("0.0.0.0:7443"), Some(7443));
        assert_eq!(port_of("[::]:7443"), Some(7443));
        assert_eq!(port_of("nonsense"), None);
        assert_eq!(host_of("[::]:7443"), "[::]");
    }

    #[test]
    fn keleustes_is_told_from_other_programs() {
        assert!(h("keleustes", "keleustes --headless").is_keleustes());
        assert!(h("tokio-rt-worker", "/opt/bin/keleustes").is_keleustes());
        assert!(!h("nginx", "nginx -g daemon off;").is_keleustes());
        assert!(h("keleustes", "keleustes --headless").headless());
        assert!(!h("keleustes", "keleustes").headless());
        assert_eq!(h("nginx", "nginx").describe(), "nginx (pid 42)".to_string());
        assert!(
            h("keleustes", "keleustes --headless")
                .describe()
                .contains("without a window")
        );
    }

    #[test]
    fn a_free_port_after_a_taken_one_is_found() {
        let taken = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
        let p = taken.local_addr().unwrap().port();
        let listen = format!("127.0.0.1:{p}");
        assert!(probe(&listen).is_err());
        let next = free_port_after(&listen, p).unwrap();
        assert!(next > p);
        assert!(probe(&format!("127.0.0.1:{next}")).is_ok());
    }

    #[cfg(target_os = "linux")]
    #[test]
    fn listening_sockets_are_read_from_proc_net_tcp() {
        let table = "  sl  local_address rem_address   st tx_queue rx_queue tr tm->when retrnsmt   uid  timeout inode
   0: 00000000:1D13 00000000:0000 0A 00000000:00000000 00:00000000 00000000  1000        0 555 1 0
   1: 0100007F:1D13 0100007F:9C40 01 00000000:00000000 00:00000000 00000000  1000        0 556 1 0
   2: 00000000:0016 00000000:0000 0A 00000000:00000000 00:00000000 00000000     0        0 557 1 0";
        // 0x1D13 = 7443; only the LISTEN (0A) row counts.
        assert_eq!(linux::listening_inodes(table, 7443), vec![555]);
        assert_eq!(linux::listening_inodes(table, 22), vec![557]);
        assert!(linux::listening_inodes(table, 80).is_empty());
    }

    #[cfg(target_os = "linux")]
    #[test]
    fn this_process_is_found_holding_its_own_port() {
        let l = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
        let p = l.local_addr().unwrap().port();
        let found = holder(p).expect("own socket visible");
        assert_eq!(found.pid, std::process::id());
    }

    /// A child that holds a port is stopped and the port comes free.
    #[cfg(unix)]
    #[test]
    fn stopping_the_holder_frees_the_port() {
        let Ok(socat) = std::process::Command::new("sh")
            .args(["-c", "command -v socat"])
            .output()
        else {
            return;
        };
        if !socat.status.success() {
            eprintln!("socat not installed; skipped");
            return;
        }
        let p = std::net::TcpListener::bind("127.0.0.1:0")
            .unwrap()
            .local_addr()
            .unwrap()
            .port();
        let listen = format!("127.0.0.1:{p}");
        let mut child = std::process::Command::new("socat")
            .args([
                &format!("TCP-LISTEN:{p},bind=127.0.0.1,reuseaddr,fork"),
                "/dev/null",
            ])
            .spawn()
            .unwrap();
        let up = Instant::now();
        while probe(&listen).is_ok() && up.elapsed() < Duration::from_secs(5) {
            std::thread::sleep(Duration::from_millis(50));
        }
        assert!(probe(&listen).is_err(), "socat holds the port");
        let r = stop_and_wait(child.id(), &listen, false, Duration::from_secs(5), || {});
        let _ = child.wait();
        assert_eq!(r, Stopped::Freed);
    }

    #[test]
    fn a_missing_process_cannot_be_signalled() {
        // pid 0x7fff_fff0 does not exist.
        let r = stop_and_wait(
            0x7fff_fff0,
            "127.0.0.1:1",
            false,
            Duration::from_millis(10),
            || {},
        );
        assert!(matches!(r, Stopped::SignalFailed(_)), "{r:?}");
    }

    #[test]
    fn headless_message_says_how_to_change_the_port() {
        let e = std::io::Error::from(std::io::ErrorKind::AddrInUse);
        let m = headless_message("0.0.0.0:1", &e);
        assert!(m.contains("keleustes config node.listen_addr"));
    }
}
