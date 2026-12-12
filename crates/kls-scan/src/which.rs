//! Finding programs on PATH. The one lookup every Keleustes process shares.

use std::ffi::{OsStr, OsString};
use std::path::{Path, PathBuf};
use std::time::Duration;

/// An executable named `bin` on PATH (PATHEXT on Windows). A `bin` with a
/// path separator is checked as given.
pub fn which(bin: &str) -> Option<PathBuf> {
    if bin.is_empty() {
        return None;
    }
    if bin.contains('/') || bin.contains(std::path::MAIN_SEPARATOR) {
        let p = PathBuf::from(bin);
        return executable(&p).then_some(p);
    }
    which_in(bin, &std::env::var_os("PATH")?)
}

/// [`which`] over an explicit PATH value.
pub fn which_in(bin: &str, path: &std::ffi::OsStr) -> Option<PathBuf> {
    let exts: Vec<String> = if cfg!(windows) {
        std::env::var("PATHEXT")
            .unwrap_or_else(|_| ".EXE;.CMD;.BAT".into())
            .split(';')
            .filter(|e| !e.is_empty())
            .map(str::to_ascii_lowercase)
            .collect()
    } else {
        vec![String::new()]
    };
    std::env::split_paths(path)
        .filter(|d| d.is_absolute())
        .flat_map(|d| exts.iter().map(move |e| d.join(format!("{bin}{e}"))))
        .find(|p| executable(p))
}

/// `path` with the directories of `more` it does not have yet, after its own.
pub fn extend(path: &OsStr, more: impl IntoIterator<Item = PathBuf>) -> OsString {
    // An empty entry would be the current directory.
    let mut dirs: Vec<PathBuf> = std::env::split_paths(path)
        .filter(|d| !d.as_os_str().is_empty())
        .collect();
    for d in more {
        if d.is_absolute() && !dirs.contains(&d) {
            dirs.push(d);
        }
    }
    std::env::join_paths(dirs).unwrap_or_else(|_| path.to_os_string())
}

/// The directories on PATH in the user's login shell. A desktop menu starts
/// programs without what the shell's own files add (Homebrew, for one).
/// Empty when the shell does not answer within `timeout`.
pub fn login_dirs(timeout: Duration) -> Vec<PathBuf> {
    if cfg!(windows) {
        return Vec::new();
    }
    std::env::var_os("SHELL")
        .map(PathBuf::from)
        .filter(|s| s.is_absolute() && executable(s))
        .map(|s| shell_dirs(&s, timeout))
        .unwrap_or_default()
}

fn shell_dirs(shell: &Path, timeout: Duration) -> Vec<PathBuf> {
    use std::io::Read;
    use std::process::{Command, Stdio};
    let child = Command::new(shell)
        .args(["-l", "-c", "printenv PATH"])
        .stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(Stdio::null())
        .spawn();
    let Ok(mut child) = child else {
        return Vec::new();
    };
    let (tx, rx) = std::sync::mpsc::channel();
    if let Some(mut out) = child.stdout.take() {
        std::thread::spawn(move || {
            let mut text = String::new();
            let _ = out.read_to_string(&mut text);
            let _ = tx.send(text);
        });
    }
    let text = rx.recv_timeout(timeout).unwrap_or_default();
    // It has answered, or it is too late.
    let _ = child.kill();
    let _ = child.wait();
    // The shell's own files may print above it.
    let last = text.lines().rev().find(|l| !l.trim().is_empty());
    std::env::split_paths(last.unwrap_or("").trim())
        .filter(|d| d.is_absolute())
        .collect()
}

/// A regular file this user may run.
pub fn executable(p: &Path) -> bool {
    let Ok(m) = std::fs::metadata(p) else {
        return false;
    };
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        m.is_file() && m.permissions().mode() & 0o111 != 0
    }
    #[cfg(not(unix))]
    {
        m.is_file()
    }
}

#[cfg(all(test, unix))]
mod tests {
    use super::*;
    use std::os::unix::fs::PermissionsExt;

    #[test]
    fn finds_only_executable_files_on_absolute_path_entries() {
        let d = tempfile::tempdir().unwrap();
        let exe = d.path().join("tool");
        std::fs::write(&exe, "#!/bin/sh\n").unwrap();
        std::fs::set_permissions(&exe, std::fs::Permissions::from_mode(0o755)).unwrap();
        std::fs::write(d.path().join("plain"), "").unwrap();
        let path = std::env::join_paths([PathBuf::from("rel"), d.path().to_path_buf()]).unwrap();
        assert_eq!(which_in("tool", &path), Some(exe));
        assert_eq!(which_in("plain", &path), None);
        assert_eq!(which_in("missing", &path), None);
    }

    #[test]
    fn a_path_grows_behind_its_own_entries() {
        let more = ["/b", "/c", "rel", "/c"].map(PathBuf::from);
        assert_eq!(extend(OsStr::new("/a:/b"), more), "/a:/b:/c");
        assert_eq!(extend(OsStr::new(""), [PathBuf::from("/c")]), "/c");
    }

    #[test]
    fn a_login_shell_tells_its_path() {
        let d = tempfile::tempdir().unwrap();
        let sh = |name: &str, body: &str| {
            let p = d.path().join(name);
            std::fs::write(&p, format!("#!/bin/sh\n{body}\n")).unwrap();
            std::fs::set_permissions(&p, std::fs::Permissions::from_mode(0o755)).unwrap();
            p
        };
        let t = Duration::from_secs(10);
        let chatty = sh("chatty", "echo Welcome; echo /x/bin:rel:/y/bin; echo");
        let want = ["/x/bin", "/y/bin"].map(PathBuf::from);
        assert_eq!(shell_dirs(&chatty, t), want);
        let slow = sh("slow", "exec sleep 30");
        assert!(shell_dirs(&slow, Duration::from_millis(100)).is_empty());
        assert!(shell_dirs(&d.path().join("gone"), t).is_empty());
    }
}
