//! The application-menu entry on Linux: `keleustes.desktop` and its icons in
//! the user's data directory (`$XDG_DATA_HOME`, usually `~/.local/share`).
//!
//! Exec names the binary by absolute path. A desktop session's PATH is set at
//! login without the shell's rc files, so it rarely holds Homebrew's bin,
//! `~/.cargo/bin` or an `install.sh --install-dir`: a bare `Exec=keleustes`
//! there launches nothing ("Could not find the program 'keleustes'").
//!
//! Installs that bring their own entry (deb, rpm, pacman, Nix) are left alone.
//! Homebrew and install.sh ship only the binary, so the window writes the entry
//! each time it starts (`keleustes install-desktop` does it on demand); a file
//! it wrote carries [`MARKER`] and is kept current, one a person wrote is not.

use std::path::{Path, PathBuf};

/// The packaged entry; Exec is rewritten to the running binary.
const TEMPLATE: &str = include_str!("../../../packaging/keleustes.desktop");
const TEMPLATE_EXEC: &str = "Exec=keleustes open %u";
/// Marks an entry this module wrote, so it may rewrite it.
pub const MARKER: &str = "X-Keleustes-Managed=true";
const FILE: &str = "keleustes.desktop";
const SCHEME: &str = "x-scheme-handler/keleustes";

const SVG: &[u8] = include_bytes!("../../../packaging/icons/keleustes.svg");
const PNGS: [(u32, &[u8]); 5] = [
    (
        32,
        include_bytes!("../../../packaging/icons/keleustes-32.png"),
    ),
    (
        64,
        include_bytes!("../../../packaging/icons/keleustes-64.png"),
    ),
    (
        128,
        include_bytes!("../../../packaging/icons/keleustes-128.png"),
    ),
    (
        256,
        include_bytes!("../../../packaging/icons/keleustes-256.png"),
    ),
    (
        512,
        include_bytes!("../../../packaging/icons/keleustes-512.png"),
    ),
];

#[derive(Debug, PartialEq, Eq)]
pub enum Outcome {
    /// Wrote (or rewrote) the entry.
    Written { entry: PathBuf, exec: PathBuf },
    /// The entry already launches this binary.
    Current { entry: PathBuf, exec: PathBuf },
    /// The package manager installed an entry; nothing written.
    Packaged(PathBuf),
    /// A user-level entry this module did not write; left as it is.
    UserOwned(PathBuf),
    /// Not applicable here (not Linux, a Nix store binary, …).
    Skipped(String),
}

impl Outcome {
    pub fn describe(&self) -> String {
        match self {
            Outcome::Written { entry, exec } => {
                format!(
                    "menu entry written: {} (runs {})",
                    entry.display(),
                    exec.display()
                )
            }
            Outcome::Current { entry, exec } => {
                format!(
                    "menu entry up to date: {} (runs {})",
                    entry.display(),
                    exec.display()
                )
            }
            Outcome::Packaged(p) => format!("menu entry installed by the package: {}", p.display()),
            Outcome::UserOwned(p) => format!(
                "{} was not written by keleustes; left as it is (--force replaces it)",
                p.display()
            ),
            Outcome::Skipped(why) => format!("no menu entry written: {why}"),
        }
    }

    pub fn json(&self) -> serde_json::Value {
        let (state, entry, exec) = match self {
            Outcome::Written { entry, exec } => ("written", Some(entry), Some(exec)),
            Outcome::Current { entry, exec } => ("current", Some(entry), Some(exec)),
            Outcome::Packaged(p) => ("packaged", Some(p), None),
            Outcome::UserOwned(p) => ("user-owned", Some(p), None),
            Outcome::Skipped(_) => ("skipped", None, None),
        };
        serde_json::json!({
            "state": state,
            "entry": entry.map(|p| p.display().to_string()),
            "exec": exec.map(|p| p.display().to_string()),
            "message": self.describe(),
        })
    }
}

/// Where things live; split out so tests run against a temp directory.
struct Env {
    exe: PathBuf,
    data_home: PathBuf,
    data_dirs: Vec<PathBuf>,
}

/// Registers the running binary in the application menu. `force` replaces an
/// entry keleustes did not write.
pub fn install(force: bool) -> Outcome {
    if !cfg!(target_os = "linux") {
        return Outcome::Skipped("the menu entry is for Linux desktops".into());
    }
    let exe = match running_exe() {
        Ok(p) => p,
        Err(e) => return Outcome::Skipped(format!("cannot locate the running binary: {e}")),
    };
    let Some(data_home) = directories::BaseDirs::new().map(|b| b.data_dir().to_path_buf()) else {
        return Outcome::Skipped("no home directory".into());
    };
    let data_dirs = std::env::var_os("XDG_DATA_DIRS")
        .filter(|v| !v.is_empty())
        .map(|v| std::env::split_paths(&v).collect())
        .unwrap_or_else(|| vec!["/usr/local/share".into(), "/usr/share".into()]);
    let env = Env {
        exe,
        data_home,
        data_dirs,
    };
    let out = install_in(&env, force);
    if let Outcome::Written { .. } = out {
        refresh(&env.data_home.join("applications"));
    }
    out
}

/// At window start: register unless opted out or running a dev build.
pub fn install_on_start() {
    if cfg!(debug_assertions) || std::env::var_os("KELEUSTES_NO_MENU_ENTRY").is_some() {
        return;
    }
    // Off the UI thread: refresh() runs xdg tools.
    std::thread::spawn(|| match install(false) {
        o @ Outcome::Written { .. } => tracing::info!("{}", o.describe()),
        o => tracing::debug!("{}", o.describe()),
    });
}

/// The binary to name in Exec: the AppImage when run from one, else this
/// executable, through a path that survives upgrades.
fn running_exe() -> std::io::Result<PathBuf> {
    if let Some(a) = std::env::var_os("APPIMAGE").filter(|a| !a.is_empty()) {
        return Ok(PathBuf::from(a));
    }
    Ok(stable_path(&std::env::current_exe()?))
}

/// Homebrew runs `<prefix>/Cellar/keleustes/<version>/bin/keleustes` (the
/// kernel resolves the bin/ symlink); that directory goes away on upgrade, so
/// name `<prefix>/bin/keleustes` (or `<prefix>/opt/keleustes/bin/keleustes`)
/// when it leads to the same file.
fn stable_path(exe: &Path) -> PathBuf {
    let parts: Vec<_> = exe.components().collect();
    let cellar = parts
        .windows(2)
        .position(|w| w[0].as_os_str() == "Cellar" && w[1].as_os_str() == "keleustes");
    if let Some(i) = cellar {
        let prefix: PathBuf = parts[..i].iter().collect();
        let real = std::fs::canonicalize(exe).ok();
        for link in [
            prefix.join("bin/keleustes"),
            prefix.join("opt/keleustes/bin/keleustes"),
        ] {
            if real.is_some() && std::fs::canonicalize(&link).ok() == real {
                return link;
            }
        }
    }
    exe.to_path_buf()
}

fn install_in(env: &Env, force: bool) -> Outcome {
    if env.exe.starts_with("/nix/store") {
        return Outcome::Skipped("the Nix package installs its own menu entry".into());
    }
    let Some(exec_value) = exec_value(&env.exe) else {
        return Outcome::Skipped(format!(
            "{} cannot be written in a desktop entry",
            env.exe.display()
        ));
    };
    let apps = env.data_home.join("applications");
    let entry = apps.join(FILE);
    let existing = std::fs::read_to_string(&entry).ok();
    match &existing {
        None => {
            if let Some(p) = env
                .data_dirs
                .iter()
                .map(|d| d.join("applications").join(FILE))
                .find(|p| p.is_file())
            {
                return Outcome::Packaged(p);
            }
        }
        Some(text) if !force && !text.lines().any(|l| l.trim() == MARKER) && !is_stale(text) => {
            return Outcome::UserOwned(entry);
        }
        Some(_) => {}
    }
    let want = render(&exec_value);
    let icons_ok = write_icons(&env.data_home);
    if existing.as_deref() == Some(want.as_str()) && matches!(icons_ok, Ok(false)) {
        return Outcome::Current {
            entry,
            exec: env.exe.clone(),
        };
    }
    if let Err(e) = icons_ok {
        tracing::warn!("menu icons: {e}");
    }
    if let Err(e) =
        std::fs::create_dir_all(&apps).and_then(|_| write_atomic(&entry, want.as_bytes()))
    {
        return Outcome::Skipped(format!("cannot write {}: {e}", entry.display()));
    }
    Outcome::Written {
        entry,
        exec: env.exe.clone(),
    }
}

/// An unmarked entry is replaced only when it is one keleustes shipped (the
/// packaged template, `just install-desktop` before this module) or its Exec
/// names an absolute path that no longer exists.
fn is_stale(text: &str) -> bool {
    if text.lines().any(|l| l.trim() == TEMPLATE_EXEC) {
        return true;
    }
    let exec = text
        .lines()
        .find_map(|l| l.trim().strip_prefix("Exec="))
        .unwrap_or("");
    let prog = match exec.strip_prefix('"') {
        Some(rest) => rest.split('"').next().unwrap_or(""),
        None => exec.split_whitespace().next().unwrap_or(""),
    };
    prog.starts_with('/') && !Path::new(prog).exists()
}

/// The packaged template with Exec naming `exec_value`, and the marker.
fn render(exec_value: &str) -> String {
    let mut out = String::new();
    for line in TEMPLATE.lines() {
        if line.trim() == TEMPLATE_EXEC {
            out.push_str(&format!("Exec={exec_value} open %u"));
        } else {
            out.push_str(line);
        }
        out.push('\n');
    }
    out.push_str(MARKER);
    out.push('\n');
    out
}

/// `path` as the program of an Exec key (Desktop Entry Specification,
/// "The Exec key"): quoted when it holds a reserved character, `%` doubled,
/// then backslashes escaped for the string value. None for a path no entry
/// can hold (not UTF-8, a control character).
fn exec_value(path: &Path) -> Option<String> {
    let s = path.to_str()?;
    if s.chars().any(|c| c.is_control()) {
        return None;
    }
    const RESERVED: &str = " \t\"'\\><~|&;$*?#()`";
    let arg = if s.chars().any(|c| RESERVED.contains(c)) {
        let mut q = String::from("\"");
        for c in s.chars() {
            if matches!(c, '"' | '`' | '$' | '\\') {
                q.push('\\');
            }
            q.push(c);
        }
        q.push('"');
        q
    } else {
        s.to_string()
    };
    Some(arg.replace('%', "%%").replace('\\', "\\\\"))
}

/// Writes the icons that differ; Ok(true) when any was written.
fn write_icons(data_home: &Path) -> std::io::Result<bool> {
    let hicolor = data_home.join("icons/hicolor");
    let mut files: Vec<(PathBuf, &[u8])> = vec![(hicolor.join("scalable/apps/keleustes.svg"), SVG)];
    for (n, bytes) in PNGS {
        files.push((hicolor.join(format!("{n}x{n}/apps/keleustes.png")), bytes));
    }
    let mut wrote = false;
    for (path, bytes) in files {
        if std::fs::read(&path).ok().as_deref() == Some(bytes) {
            continue;
        }
        std::fs::create_dir_all(path.parent().expect("icon path has a parent"))?;
        write_atomic(&path, bytes)?;
        wrote = true;
    }
    Ok(wrote)
}

fn write_atomic(path: &Path, bytes: &[u8]) -> std::io::Result<()> {
    let tmp = path.with_extension("keleustes-tmp");
    std::fs::write(&tmp, bytes)?;
    std::fs::rename(&tmp, path)
}

/// Best effort: update the MIME cache and claim keleustes:// links when no
/// other handler has them. Desktops also watch the directory themselves.
fn refresh(apps: &Path) {
    use std::process::{Command, Stdio};
    let quiet = |c: &mut Command| {
        c.stdin(Stdio::null())
            .stdout(Stdio::null())
            .stderr(Stdio::null())
            .status()
            .is_ok_and(|s| s.success())
    };
    quiet(Command::new("update-desktop-database").arg(apps));
    let current = Command::new("xdg-mime")
        .args(["query", "default", SCHEME])
        .stderr(Stdio::null())
        .output()
        .map(|o| String::from_utf8_lossy(&o.stdout).trim().to_string());
    if let Ok(cur) = current
        && (cur.is_empty() || cur == FILE)
    {
        quiet(Command::new("xdg-mime").args(["default", FILE, SCHEME]));
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn env(dir: &Path, exe: &str) -> Env {
        Env {
            exe: exe.into(),
            data_home: dir.join("home"),
            data_dirs: vec![dir.join("sys")],
        }
    }

    fn entry(dir: &Path) -> PathBuf {
        dir.join("home/applications").join(FILE)
    }

    #[test]
    fn template_has_the_exec_line() {
        assert!(TEMPLATE.lines().any(|l| l.trim() == TEMPLATE_EXEC));
    }

    #[test]
    fn exec_is_absolute_and_escaped() {
        assert_eq!(
            exec_value(Path::new("/home/linuxbrew/.linuxbrew/bin/keleustes")).unwrap(),
            "/home/linuxbrew/.linuxbrew/bin/keleustes"
        );
        assert_eq!(
            exec_value(Path::new("/opt/My Apps/keleustes")).unwrap(),
            "\"/opt/My Apps/keleustes\""
        );
        // $ quoted and backslashed, then the backslash escaped for the value.
        assert_eq!(exec_value(Path::new("/a$b/k")).unwrap(), "\"/a\\\\$b/k\"");
        assert_eq!(exec_value(Path::new("/100%/k")).unwrap(), "/100%%/k");
        assert_eq!(exec_value(Path::new("/a\nb")), None);
    }

    #[test]
    fn writes_then_reports_current() {
        let t = tempfile::tempdir().unwrap();
        let e = env(t.path(), "/usr/local/bin/keleustes");
        let out = install_in(&e, false);
        assert!(matches!(out, Outcome::Written { .. }), "{out:?}");
        let text = std::fs::read_to_string(entry(t.path())).unwrap();
        assert!(
            text.contains("Exec=/usr/local/bin/keleustes open %u\n"),
            "{text}"
        );
        assert!(text.contains(MARKER));
        assert!(
            t.path()
                .join("home/icons/hicolor/256x256/apps/keleustes.png")
                .is_file()
        );
        assert!(matches!(install_in(&e, false), Outcome::Current { .. }));
        // A new binary path rewrites the managed entry.
        let moved = env(t.path(), "/home/u/.cargo/bin/keleustes");
        assert!(matches!(install_in(&moved, false), Outcome::Written { .. }));
        assert!(
            std::fs::read_to_string(entry(t.path()))
                .unwrap()
                .contains("Exec=/home/u/.cargo/bin/keleustes ")
        );
    }

    #[test]
    fn leaves_a_packaged_entry_alone() {
        let t = tempfile::tempdir().unwrap();
        let sys = t.path().join("sys/applications");
        std::fs::create_dir_all(&sys).unwrap();
        std::fs::write(sys.join(FILE), TEMPLATE).unwrap();
        let out = install_in(&env(t.path(), "/usr/bin/keleustes"), false);
        assert_eq!(out, Outcome::Packaged(sys.join(FILE)));
        assert!(!entry(t.path()).exists());
    }

    #[test]
    fn replaces_the_old_bare_entry_but_not_a_custom_one() {
        let t = tempfile::tempdir().unwrap();
        let e = env(t.path(), "/usr/local/bin/keleustes");
        std::fs::create_dir_all(entry(t.path()).parent().unwrap()).unwrap();
        // What `just install-desktop` wrote before: Exec=keleustes.
        std::fs::write(entry(t.path()), TEMPLATE).unwrap();
        assert!(matches!(install_in(&e, false), Outcome::Written { .. }));

        let custom =
            "[Desktop Entry]\nType=Application\nName=K\nExec=/usr/bin/env keleustes open %u\n";
        std::fs::write(entry(t.path()), custom).unwrap();
        assert_eq!(install_in(&e, false), Outcome::UserOwned(entry(t.path())));
        assert_eq!(std::fs::read_to_string(entry(t.path())).unwrap(), custom);
        assert!(matches!(install_in(&e, true), Outcome::Written { .. }));

        // An absolute Exec that no longer exists (an upgraded-away Cellar path).
        let gone =
            "[Desktop Entry]\nExec=/nonexistent/Cellar/keleustes/0.1/bin/keleustes open %u\n";
        std::fs::write(entry(t.path()), gone).unwrap();
        assert!(matches!(install_in(&e, false), Outcome::Written { .. }));
    }

    #[test]
    fn skips_nix() {
        let t = tempfile::tempdir().unwrap();
        let out = install_in(
            &env(t.path(), "/nix/store/abc-keleustes/bin/keleustes"),
            false,
        );
        assert!(matches!(out, Outcome::Skipped(_)));
    }

    #[cfg(unix)]
    #[test]
    fn homebrew_cellar_maps_to_the_linked_bin() {
        let t = tempfile::tempdir().unwrap();
        let real = t.path().join("Cellar/keleustes/0.1.0/bin/keleustes");
        std::fs::create_dir_all(real.parent().unwrap()).unwrap();
        std::fs::write(&real, b"").unwrap();
        std::fs::create_dir_all(t.path().join("bin")).unwrap();
        std::os::unix::fs::symlink(&real, t.path().join("bin/keleustes")).unwrap();
        assert_eq!(stable_path(&real), t.path().join("bin/keleustes"));
        // Not linked: the Cellar path is all there is.
        std::fs::remove_file(t.path().join("bin/keleustes")).unwrap();
        assert_eq!(stable_path(&real), real);
    }
}
