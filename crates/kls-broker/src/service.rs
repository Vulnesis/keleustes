//! `kls-broker service`: run the broker as the user's own service, a
//! systemd user unit on Linux or a launchd agent on macOS, so a broker
//! installed by a belai host or `install.sh --broker` keeps running without
//! root and comes back after a restart. Every program is called with a fixed
//! argv; nothing here runs a shell.

use anyhow::{Result, bail};
use serde::Serialize;
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};

/// The systemd unit name.
pub const UNIT: &str = "kls-broker.service";
/// The launchd label.
pub const LABEL: &str = "is.vulnes.kls-broker";

/// Where the proxy listens unless told otherwise.
pub const LISTEN: &str = "127.0.0.1:18090";

/// Where the service stands.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize)]
#[serde(rename_all = "lowercase")]
pub enum State {
    /// Installed and running.
    Active,
    /// Installed and not running.
    Inactive,
    /// No unit or agent is installed.
    Absent,
    /// This platform has no user service manager Keleustes knows.
    Unsupported,
}

/// A path the unit may name: absolute and plain, so neither systemd's
/// quoting nor a plist's XML needs escaping.
pub fn plain_path(p: &Path) -> Result<String> {
    let s = p.to_str().unwrap_or("");
    if !p.is_absolute()
        || s.is_empty()
        || !s
            .chars()
            .all(|c| c.is_ascii_alphanumeric() || matches!(c, '/' | '.' | '_' | '-' | '+' | '@'))
    {
        bail!(
            "{} cannot go in a service definition (use a path of letters, digits and . _ - + @)",
            p.display()
        );
    }
    Ok(s.to_string())
}

/// The path a service definition should name for `exe`. A Homebrew binary
/// resolves into `Cellar/<formula>/<version>/`, which `brew upgrade` and
/// `brew cleanup` delete, so the unit would stop starting after the next
/// upgrade. The formula's `opt/<formula>` link survives upgrades and is used
/// when it leads to the same file.
pub fn stable_exe(exe: &Path) -> PathBuf {
    let parts: Vec<_> = exe.components().collect();
    let Some(i) = parts.iter().position(|c| c.as_os_str() == "Cellar") else {
        return exe.to_path_buf();
    };
    if parts.len() < i + 4 {
        return exe.to_path_buf();
    }
    let prefix: PathBuf = parts[..i].iter().collect();
    let rest: PathBuf = parts[i + 3..].iter().collect();
    let opt = prefix.join("opt").join(parts[i + 1]).join(rest);
    match (opt.canonicalize(), exe.canonicalize()) {
        (Ok(a), Ok(b)) if a == b => opt,
        _ => exe.to_path_buf(),
    }
}

/// The systemd user unit.
pub fn systemd_unit(exe: &str, data: &str, listen: &str) -> String {
    format!(
        "[Unit]\n\
         Description=Keleustes local model broker\n\
         After=network-online.target\n\
         \n\
         [Service]\n\
         ExecStart={exe} --data {data} run --listen {listen}\n\
         Restart=on-failure\n\
         RestartSec=5\n\
         TimeoutStopSec=180\n\
         \n\
         [Install]\n\
         WantedBy=default.target\n"
    )
}

/// The launchd agent.
pub fn launchd_plist(exe: &str, data: &str, listen: &str) -> String {
    let log = format!("{data}/service.log");
    format!(
        r#"<?xml version="1.0" encoding="UTF-8"?>
<!DOCTYPE plist PUBLIC "-//Apple//DTD PLIST 1.0//EN" "http://www.apple.com/DTDs/PropertyList-1.0.dtd">
<plist version="1.0">
<dict>
  <key>Label</key><string>{LABEL}</string>
  <key>ProgramArguments</key>
  <array>
    <string>{exe}</string>
    <string>--data</string>
    <string>{data}</string>
    <string>run</string>
    <string>--listen</string>
    <string>{listen}</string>
  </array>
  <key>RunAtLoad</key><true/>
  <key>KeepAlive</key><dict><key>SuccessfulExit</key><false/></dict>
  <key>ExitTimeOut</key><integer>180</integer>
  <key>StandardOutPath</key><string>{log}</string>
  <key>StandardErrorPath</key><string>{log}</string>
</dict>
</plist>
"#
    )
}

/// A listen address the unit may carry: `host:port` of plain characters.
pub fn plain_listen(s: &str) -> Result<()> {
    let ok = !s.is_empty()
        && s.len() <= 64
        && s.parse::<std::net::SocketAddr>().is_ok()
        && s.chars()
            .all(|c| c.is_ascii_alphanumeric() || matches!(c, '.' | ':' | '[' | ']'));
    if !ok {
        bail!("--listen must be an address and port such as 127.0.0.1:18090");
    }
    Ok(())
}

/// Runs one fixed program and reports whether it exited 0. Tests replace it.
pub trait Runner {
    fn run(&self, program: &str, args: &[&str]) -> Result<bool>;
}

/// The real runner: no stdin, output passed through.
pub struct Exec;

impl Runner for Exec {
    fn run(&self, program: &str, args: &[&str]) -> Result<bool> {
        let st = Command::new(program)
            .args(args)
            .stdin(Stdio::null())
            .status()
            .map_err(|e| anyhow::anyhow!("{program}: {e}"))?;
        Ok(st.success())
    }
}

/// The service manager for one platform.
pub struct Manager<'a> {
    pub os: &'a str,
    pub home: PathBuf,
    pub uid: u32,
    pub run: &'a dyn Runner,
}

impl Manager<'_> {
    /// The unit or agent file.
    pub fn file(&self) -> Option<PathBuf> {
        match self.os {
            "linux" => Some(self.home.join(".config/systemd/user").join(UNIT)),
            "macos" => Some(
                self.home
                    .join("Library/LaunchAgents")
                    .join(format!("{LABEL}.plist")),
            ),
            _ => None,
        }
    }

    /// The address the installed service listens on, so installing again
    /// after an upgrade keeps it.
    pub fn listen(&self) -> Option<String> {
        let text = std::fs::read_to_string(self.file()?).ok()?;
        let after = text.split_once("--listen")?.1;
        // `--listen ADDR` in the unit, the next <string> in the agent.
        let addr = match self.os {
            "linux" => after.split_whitespace().next()?,
            _ => after.split_once("<string>")?.1.split_once('<')?.0,
        };
        plain_listen(addr).is_ok().then(|| addr.to_string())
    }

    fn domain(&self) -> String {
        format!("gui/{}", self.uid)
    }

    pub fn install(&self, exe: &Path, data: &Path, listen: &str) -> Result<PathBuf> {
        let Some(file) = self.file() else {
            bail!("kls-broker service runs on Linux (systemd) and macOS (launchd)");
        };
        let (exe, data) = (plain_path(exe)?, plain_path(data)?);
        plain_listen(listen)?;
        let text = match self.os {
            "linux" => systemd_unit(&exe, &data, listen),
            _ => launchd_plist(&exe, &data, listen),
        };
        if let Some(dir) = file.parent() {
            std::fs::create_dir_all(dir)?;
        }
        std::fs::write(&file, text)?;
        let f = file.to_string_lossy().into_owned();
        let ok = match self.os {
            "linux" => {
                // restart, not `enable --now`: a reinstall after an upgrade or a
                // rejoin must replace a broker that is already running.
                self.run.run("systemctl", &["--user", "daemon-reload"])?
                    && self.run.run("systemctl", &["--user", "enable", UNIT])?
                    && self.run.run("systemctl", &["--user", "restart", UNIT])?
            }
            _ => {
                // A loaded agent is replaced: bootout fails harmlessly when
                // none is loaded.
                let _ = self.run.run(
                    "launchctl",
                    &["bootout", &format!("{}/{LABEL}", self.domain())],
                );
                self.run
                    .run("launchctl", &["bootstrap", &self.domain(), &f])?
            }
        };
        if !ok {
            bail!("the service manager refused {}", file.display());
        }
        Ok(file)
    }

    /// The installed definition, or why there is none to start or stop.
    fn installed(&self) -> Result<PathBuf> {
        match self.file() {
            None => bail!("kls-broker service runs on Linux (systemd) and macOS (launchd)"),
            Some(f) if !f.exists() => bail!("no service is installed: kls-broker service install"),
            Some(f) => Ok(f),
        }
    }

    pub fn start(&self) -> Result<()> {
        let f = self.installed()?;
        let ok = match self.os {
            "linux" => self.run.run("systemctl", &["--user", "start", UNIT])?,
            // Loaded, though its process may have ended.
            _ if self.state() == State::Active => self.run.run(
                "launchctl",
                &["kickstart", &format!("{}/{LABEL}", self.domain())],
            )?,
            _ => self.run.run(
                "launchctl",
                &["bootstrap", &self.domain(), &f.to_string_lossy()],
            )?,
        };
        if !ok {
            bail!("the service manager did not start {UNIT}");
        }
        Ok(())
    }

    /// Stops the broker and, through its TERM handler, its model servers.
    pub fn stop(&self) -> Result<()> {
        self.installed()?;
        if self.state() != State::Active {
            return Ok(());
        }
        let ok = match self.os {
            "linux" => self.run.run("systemctl", &["--user", "stop", UNIT])?,
            _ => self.run.run(
                "launchctl",
                &["bootout", &format!("{}/{LABEL}", self.domain())],
            )?,
        };
        if !ok {
            bail!("the service manager did not stop {UNIT}");
        }
        Ok(())
    }

    pub fn uninstall(&self) -> Result<()> {
        let Some(file) = self.file() else {
            bail!("kls-broker service runs on Linux (systemd) and macOS (launchd)");
        };
        match self.os {
            "linux" => {
                let _ = self
                    .run
                    .run("systemctl", &["--user", "disable", "--now", UNIT])?;
            }
            _ => {
                let _ = self.run.run(
                    "launchctl",
                    &["bootout", &format!("{}/{LABEL}", self.domain())],
                )?;
            }
        }
        if file.exists() {
            std::fs::remove_file(&file)?;
        }
        if self.os == "linux" {
            let _ = self.run.run("systemctl", &["--user", "daemon-reload"])?;
        }
        Ok(())
    }

    pub fn state(&self) -> State {
        let Some(file) = self.file() else {
            return State::Unsupported;
        };
        if !file.exists() {
            return State::Absent;
        }
        let active = match self.os {
            "linux" => self
                .run
                .run("systemctl", &["--user", "--quiet", "is-active", UNIT]),
            _ => self.run.run(
                "launchctl",
                &["print", &format!("{}/{LABEL}", self.domain())],
            ),
        };
        match active {
            Ok(true) => State::Active,
            _ => State::Inactive,
        }
    }
}

/// Unloads this process's own launchd agent before a wanted exit. An agent
/// installed before `SuccessfulExit` was set would be started again, and a
/// loaded agent that exited would block the next `service start`. Nothing to
/// do elsewhere: systemd leaves a clean exit alone.
pub fn leave_launchd() {
    if !std::env::var("XPC_SERVICE_NAME").is_ok_and(|n| n == LABEL) {
        return;
    }
    let target = format!("{}/{LABEL}", this_host(&Exec).domain());
    let Ok(mut c) = Command::new("launchctl")
        .args(["bootout", &target])
        .stdin(Stdio::null())
        .spawn()
    else {
        return;
    };
    // bootout may itself wait for this process to end: give it time to ask,
    // not to finish.
    for _ in 0..30 {
        if !matches!(c.try_wait(), Ok(None)) {
            return;
        }
        std::thread::sleep(std::time::Duration::from_millis(100));
    }
}

/// The manager for this host.
pub fn this_host(run: &dyn Runner) -> Manager<'_> {
    let home = std::env::var_os("HOME")
        .map(PathBuf::from)
        .unwrap_or_else(|| PathBuf::from("/"));
    Manager {
        os: std::env::consts::OS,
        home,
        // SAFETY: getuid has no preconditions and cannot fail.
        uid: unsafe { libc::getuid() },
        run,
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::sync::Mutex;

    struct Fake(Mutex<Vec<String>>, bool);
    impl Runner for Fake {
        fn run(&self, program: &str, args: &[&str]) -> Result<bool> {
            self.0
                .lock()
                .unwrap()
                .push(format!("{program} {}", args.join(" ")));
            Ok(self.1)
        }
    }

    #[test]
    fn systemd_install_state_uninstall() {
        let d = tempfile::tempdir().unwrap();
        let fake = Fake(Mutex::new(Vec::new()), true);
        let m = Manager {
            os: "linux",
            home: d.path().to_path_buf(),
            uid: 1000,
            run: &fake,
        };
        assert_eq!(m.state(), State::Absent);
        let f = m
            .install(
                Path::new("/home/u/.local/bin/kls-broker"),
                Path::new("/home/u/.local/share/kls-broker"),
                "127.0.0.1:18090",
            )
            .unwrap();
        let text = std::fs::read_to_string(&f).unwrap();
        assert!(text.contains(
            "ExecStart=/home/u/.local/bin/kls-broker --data /home/u/.local/share/kls-broker run --listen 127.0.0.1:18090\n"
        ));
        assert_eq!(m.state(), State::Active);
        m.uninstall().unwrap();
        assert!(!f.exists());
        assert_eq!(
            fake.0.lock().unwrap().as_slice(),
            [
                "systemctl --user daemon-reload",
                "systemctl --user enable kls-broker.service",
                "systemctl --user restart kls-broker.service",
                "systemctl --user --quiet is-active kls-broker.service",
                "systemctl --user disable --now kls-broker.service",
                "systemctl --user daemon-reload",
            ]
        );
    }

    #[test]
    fn start_and_stop_need_an_installed_service() {
        let mac = format!("gui/501/{LABEL}");
        for (os, want) in [
            (
                "linux",
                vec![
                    "systemctl --user start kls-broker.service".to_string(),
                    "systemctl --user --quiet is-active kls-broker.service".into(),
                    "systemctl --user stop kls-broker.service".into(),
                ],
            ),
            (
                "macos",
                vec![
                    format!("launchctl print {mac}"),
                    format!("launchctl kickstart {mac}"),
                    format!("launchctl print {mac}"),
                    format!("launchctl bootout {mac}"),
                ],
            ),
        ] {
            let d = tempfile::tempdir().unwrap();
            let fake = Fake(Mutex::new(Vec::new()), true);
            let m = Manager {
                os,
                home: d.path().to_path_buf(),
                uid: 501,
                run: &fake,
            };
            assert!(m.start().is_err());
            assert!(m.stop().is_err());
            assert!(fake.0.lock().unwrap().is_empty(), "nothing ran");
            m.install(Path::new("/x/kls-broker"), Path::new("/d"), "127.0.0.1:1")
                .unwrap();
            fake.0.lock().unwrap().clear();
            m.start().unwrap();
            m.stop().unwrap();
            assert_eq!(*fake.0.lock().unwrap(), want);
        }
    }

    #[test]
    fn a_reinstall_can_keep_the_address() {
        for os in ["linux", "macos"] {
            let d = tempfile::tempdir().unwrap();
            let fake = Fake(Mutex::new(Vec::new()), true);
            let m = Manager {
                os,
                home: d.path().to_path_buf(),
                uid: 501,
                run: &fake,
            };
            assert_eq!(m.listen(), None);
            for a in ["0.0.0.0:9000", "[::1]:9001"] {
                m.install(Path::new("/x/kls-broker"), Path::new("/d"), a)
                    .unwrap();
                assert_eq!(m.listen().as_deref(), Some(a), "{os}");
            }
        }
    }

    /// A wanted exit must not bring the broker and its models back, and the
    /// service manager must outwait the slowest server.
    #[test]
    fn definitions_leave_a_clean_exit_alone() {
        let u = systemd_unit("/x", "/d", "127.0.0.1:1");
        assert!(u.contains("Restart=on-failure\n") && u.contains("TimeoutStopSec=180\n"));
        let p = launchd_plist("/x", "/d", "127.0.0.1:1");
        assert!(p.contains("<key>SuccessfulExit</key><false/>"));
        assert!(p.contains("<key>ExitTimeOut</key><integer>180</integer>"));
    }

    #[test]
    fn launchd_install_names_the_gui_domain() {
        let d = tempfile::tempdir().unwrap();
        let fake = Fake(Mutex::new(Vec::new()), true);
        let m = Manager {
            os: "macos",
            home: d.path().to_path_buf(),
            uid: 501,
            run: &fake,
        };
        let f = m
            .install(
                Path::new("/opt/homebrew/bin/kls-broker"),
                Path::new("/Users/u/.local/share/kls-broker"),
                "127.0.0.1:18090",
            )
            .unwrap();
        assert!(f.ends_with("Library/LaunchAgents/is.vulnes.kls-broker.plist"));
        let text = std::fs::read_to_string(&f).unwrap();
        assert!(text.contains("<string>/opt/homebrew/bin/kls-broker</string>"));
        let calls = fake.0.lock().unwrap();
        assert_eq!(
            calls.last().unwrap(),
            &format!("launchctl bootstrap gui/501 {}", f.display())
        );
    }

    #[test]
    fn refuses_unplain_paths_listen_and_platforms() {
        let d = tempfile::tempdir().unwrap();
        let fake = Fake(Mutex::new(Vec::new()), true);
        let m = Manager {
            os: "linux",
            home: d.path().to_path_buf(),
            uid: 1000,
            run: &fake,
        };
        let data = Path::new("/d");
        assert!(
            m.install(Path::new("/a b/kls-broker"), data, "127.0.0.1:1")
                .is_err()
        );
        assert!(
            m.install(Path::new("rel/kls-broker"), data, "127.0.0.1:1")
                .is_err()
        );
        assert!(
            m.install(Path::new("/x/kls-broker"), data, "127.0.0.1:1\nX=1")
                .is_err()
        );
        assert!(
            m.install(Path::new("/x/kls-broker"), data, "localhost")
                .is_err()
        );
        assert!(fake.0.lock().unwrap().is_empty(), "nothing ran");
        let w = Manager {
            os: "windows",
            home: d.path().to_path_buf(),
            uid: 0,
            run: &fake,
        };
        assert_eq!(w.state(), State::Unsupported);
        assert!(w.install(Path::new("/x/k"), data, "127.0.0.1:1").is_err());
    }

    #[test]
    fn a_refusing_manager_is_an_error() {
        let d = tempfile::tempdir().unwrap();
        let fake = Fake(Mutex::new(Vec::new()), false);
        let m = Manager {
            os: "linux",
            home: d.path().to_path_buf(),
            uid: 1000,
            run: &fake,
        };
        assert!(
            m.install(
                Path::new("/x/kls-broker"),
                Path::new("/d"),
                "127.0.0.1:18090"
            )
            .is_err()
        );
        assert_eq!(m.state(), State::Inactive);
    }

    #[cfg(unix)]
    #[test]
    fn a_homebrew_cellar_path_becomes_the_opt_link() {
        let d = tempfile::tempdir().unwrap();
        let cellar = d.path().join("Cellar/keleustes/0.1.0/bin");
        std::fs::create_dir_all(&cellar).unwrap();
        let exe = cellar.join("kls-broker");
        std::fs::write(&exe, b"").unwrap();
        // No opt link: the path is kept as it is.
        assert_eq!(stable_exe(&exe), exe);
        std::fs::create_dir_all(d.path().join("opt")).unwrap();
        std::os::unix::fs::symlink(
            d.path().join("Cellar/keleustes/0.1.0"),
            d.path().join("opt/keleustes"),
        )
        .unwrap();
        assert_eq!(
            stable_exe(&exe),
            d.path().join("opt/keleustes/bin/kls-broker")
        );
        // A path outside any Cellar is untouched.
        let plain = d.path().join("kls-broker");
        assert_eq!(stable_exe(&plain), plain);
    }
}
