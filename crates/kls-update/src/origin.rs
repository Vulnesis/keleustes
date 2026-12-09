//! Where one installed binary came from, from its own path and its package
//! manager's records.

use crate::component::Component;
use crate::release;
use crate::swap;
use crate::sys::Sys;
use crate::version::Version;
use serde_json::Value;
use std::path::{Path, PathBuf};
use std::time::Duration;

/// The tap and bucket Vulnesis publishes to.
pub const TAP: &str = "vulnesis/tap";
pub const BUCKET: &str = "vulnesis";
/// The flake reference that follows releases.
pub const NIX_RELEASE: &str = "github:Vulnesis/keleustes/release";
const QUICK: Duration = Duration::from_secs(60);

#[derive(Clone, Debug, PartialEq)]
pub enum Origin {
    /// `<prefix>/Cellar/<formula>/…` from [`TAP`].
    Brew { prefix: PathBuf },
    /// `<root>/apps/<name>/…` from [`BUCKET`].
    Scoop { root: PathBuf },
    /// An entry of this user's Nix profile that follows [`NIX_RELEASE`].
    Nix { entry: String, link: PathBuf },
    /// A GitHub release asset, unchanged since it was published, in a
    /// directory this user can write.
    Release { asset: String },
    /// Anything else: never replaced.
    Other { why: String, command: String },
}

impl Origin {
    pub fn name(&self) -> &'static str {
        match self {
            Origin::Brew { .. } => "brew",
            Origin::Scoop { .. } => "scoop",
            Origin::Nix { .. } => "nix",
            Origin::Release { .. } => "release",
            Origin::Other { .. } => "other",
        }
    }

    /// The package manager whose catalogue says which version there is.
    pub fn catalogue(&self) -> Option<&Path> {
        match self {
            Origin::Brew { prefix } => Some(prefix),
            Origin::Scoop { root } => Some(root),
            _ => None,
        }
    }

    /// The path that leads to the newest installed version of `c`, whose
    /// binary is `exe` now: a package manager's link, not the versioned
    /// directory the link leads to.
    pub fn current(&self, c: Component, exe: &Path, os: &str) -> PathBuf {
        match self {
            Origin::Brew { prefix } => prefix
                .join("opt")
                .join(c.package())
                .join("bin")
                .join(c.bin()),
            Origin::Scoop { root } => root
                .join("apps")
                .join(c.package())
                .join("current")
                .join(c.file_name(os)),
            Origin::Nix { link, .. } => link.clone(),
            Origin::Release { .. } | Origin::Other { .. } => exe.to_path_buf(),
        }
    }
}

fn other(why: impl Into<String>, command: impl Into<String>) -> Origin {
    Origin::Other {
        why: why.into(),
        command: command.into(),
    }
}

/// The directory above `marker/<name>` in `exe`, with the path below it.
fn above(exe: &Path, marker: &str) -> Option<(PathBuf, Vec<String>)> {
    let parts: Vec<_> = exe.components().collect();
    let at = parts
        .iter()
        .position(|p| p.as_os_str().to_string_lossy().eq_ignore_ascii_case(marker))?;
    Some((
        parts[..at].iter().collect(),
        parts[at + 1..]
            .iter()
            .map(|p| p.as_os_str().to_string_lossy().into_owned())
            .collect(),
    ))
}

/// Windows canonical paths start with `\\?\`, which `cmd.exe`, and so
/// `scoop.cmd`, does not take.
fn plain(p: PathBuf) -> PathBuf {
    match p.to_str().and_then(|s| s.strip_prefix(r"\\?\")) {
        Some(rest) if rest.as_bytes().get(1) == Some(&b':') => PathBuf::from(rest),
        _ => p,
    }
}

/// The real file behind `path`: symlinks resolved, and a Scoop shim followed
/// to the program it starts.
pub fn resolve(path: &Path) -> PathBuf {
    let real = plain(std::fs::canonicalize(path).unwrap_or_else(|_| path.to_path_buf()));
    let in_shims = real
        .parent()
        .and_then(Path::file_name)
        .is_some_and(|d| d.eq_ignore_ascii_case("shims"));
    if in_shims
        && let Ok(text) = std::fs::read_to_string(real.with_extension("shim"))
        && let Some(target) = text.lines().find_map(|l| {
            let (k, v) = l.split_once('=')?;
            (k.trim() == "path").then(|| PathBuf::from(v.trim().trim_matches('"')))
        })
    {
        return target;
    }
    real
}

fn json(p: &Path) -> Option<Value> {
    serde_json::from_slice(&std::fs::read(p).ok()?).ok()
}

/// Finds the origin of `exe` ([`resolve`]d), which reports `version`.
pub async fn detect(sys: &dyn Sys, c: Component, exe: &Path, version: &Version) -> Origin {
    if let Some((prefix, rest)) = above(exe, "Cellar") {
        return brew(c, prefix, &rest);
    }
    if let Some((root, rest)) = above(exe, "apps")
        && rest.len() >= 2
        && (root.join("shims").is_dir() || root.join("buckets").is_dir())
    {
        return scoop(c, root, &rest[0]);
    }
    if exe.starts_with("/nix/store") {
        return nix(sys, c, exe).await;
    }
    if c == Component::Keleustes && std::env::var_os("APPIMAGE").is_some() {
        return other("an AppImage cannot replace itself", c.manual(sys.os()));
    }
    github(sys, c, exe, version).await
}

fn brew(c: Component, prefix: PathBuf, rest: &[String]) -> Origin {
    let upgrade = format!("brew upgrade --formula {TAP}/{}", c.package());
    let [formula, version, ..] = rest else {
        return other("an unfamiliar Homebrew layout", upgrade);
    };
    let receipt = json(
        &prefix
            .join("Cellar")
            .join(formula)
            .join(version)
            .join("INSTALL_RECEIPT.json"),
    );
    let tap = receipt
        .as_ref()
        .and_then(|r| r["source"]["tap"].as_str())
        .unwrap_or("");
    if formula != c.package() || tap != TAP {
        return other(
            format!("installed from another Homebrew formula ({tap}/{formula})"),
            format!(
                "brew uninstall {formula} && brew install {TAP}/{}",
                c.package()
            ),
        );
    }
    Origin::Brew { prefix }
}

fn scoop(c: Component, root: PathBuf, app: &str) -> Origin {
    let info = json(&root.join("apps").join(app).join("current/install.json"));
    let bucket = info
        .as_ref()
        .and_then(|i| i["bucket"].as_str())
        .unwrap_or("");
    if app != c.package() || bucket != BUCKET {
        return other(
            format!("installed from another Scoop manifest ({bucket}/{app})"),
            format!(
                "scoop uninstall {app}; scoop install {BUCKET}/{}",
                c.package()
            ),
        );
    }
    // A global install needs an administrator.
    if !swap::dir_writable(&root.join("apps").join(app).join("x")) {
        return other(
            "a global Scoop install needs an administrator",
            format!("scoop update -g {app}"),
        );
    }
    Origin::Scoop { root }
}

/// `nix` with the two features its profile commands need, whatever nix.conf
/// says.
pub fn nix_argv(args: &[&str]) -> Vec<String> {
    ["nix", "--extra-experimental-features", "nix-command flakes"]
        .iter()
        .chain(args)
        .map(|s| s.to_string())
        .collect()
}

async fn nix(sys: &dyn Sys, c: Component, exe: &Path) -> Origin {
    let rebuild = other(
        "managed by a Nix configuration, not a profile",
        "update the flake input, then rebuild your configuration",
    );
    let store: PathBuf = exe.components().take(4).collect();
    let Ok(ran) = sys
        .run(&nix_argv(&["profile", "list", "--json"]), &[], QUICK)
        .await
    else {
        return rebuild;
    };
    // Warnings may come before the JSON.
    let list: Value = ran
        .out
        .find('{')
        .and_then(|at| {
            serde_json::Deserializer::from_str(&ran.out[at..])
                .into_iter()
                .next()
        })
        .and_then(Result::ok)
        .unwrap_or_default();
    // Entries are named in current Nix; older ones have only a position,
    // which an upgrade of something else can change.
    let Some((entry, e)) = list["elements"].as_object().and_then(|m| {
        m.iter().find(|(_, e)| {
            e["storePaths"]
                .as_array()
                .is_some_and(|ps| ps.iter().any(|p| p.as_str().map(Path::new) == Some(&store)))
        })
    }) else {
        return rebuild;
    };
    let url = e["originalUrl"].as_str().unwrap_or("");
    if !url.eq_ignore_ascii_case(NIX_RELEASE) {
        return other(
            format!("its Nix profile entry follows {url}, not the releases"),
            format!("nix profile remove {entry} && nix profile install {NIX_RELEASE}"),
        );
    }
    let home = std::env::var_os("HOME")
        .map(PathBuf::from)
        .unwrap_or_default();
    let link = [
        home.join(".nix-profile/bin"),
        home.join(".local/state/nix/profile/bin"),
    ]
    .into_iter()
    .map(|d| d.join(c.bin()))
    .find(|p| p.exists());
    match link {
        Some(link) => Origin::Nix {
            entry: entry.clone(),
            link,
        },
        None => rebuild,
    }
}

async fn github(sys: &dyn Sys, c: Component, exe: &Path, version: &Version) -> Origin {
    let manual = c.manual(sys.os());
    let sums = match release::checksums(sys, c, version).await {
        Ok(s) => s.unwrap_or_default(),
        Err(e) => return other(format!("could not check where it came from: {e:#}"), manual),
    };
    let path = exe.to_path_buf();
    let sha = tokio::task::spawn_blocking(move || swap::sha256(&path)).await;
    let Ok(Ok(sha)) = sha else {
        return other("its file cannot be read", manual);
    };
    let assets = c.assets(sys.os(), sys.arch());
    let Some(asset) = release::entries(&sums)
        .find(|(h, name)| *h == sha && assets.iter().any(|a| a == name))
        .map(|(_, name)| name.to_string())
    else {
        return other("not a published release binary", manual);
    };
    if !swap::dir_writable(exe) {
        let dir = exe.parent().unwrap_or(exe).display().to_string();
        return other(format!("{dir} needs an administrator to change"), manual);
    }
    Origin::Release { asset }
}

#[cfg(test)]
mod tests {
    use super::plain;
    use std::path::{Path, PathBuf};

    #[test]
    fn drive_paths_lose_the_verbatim_prefix() {
        for (from, to) in [
            (r"\\?\C:\Users\u\belai.exe", r"C:\Users\u\belai.exe"),
            (r"\\?\UNC\server\x", r"\\?\UNC\server\x"),
            ("/usr/bin/belai", "/usr/bin/belai"),
        ] {
            assert_eq!(plain(PathBuf::from(from)), Path::new(to));
        }
    }
}
