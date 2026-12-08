//! Looking at an installed program, finding its next version, installing it.

use crate::component::Component;
use crate::origin::{self, BUCKET, Origin, TAP};
use crate::swap;
use crate::sys::{Ran, Sys};
use crate::version::{Version, version_in};
use crate::{release, sys};
use anyhow::{Context, Result, anyhow, bail};
use serde_json::Value;
use std::path::{Path, PathBuf};
use std::time::Duration;

const QUICK: Duration = Duration::from_secs(60);
const REFRESH: Duration = Duration::from_secs(5 * 60);
const INSTALL: Duration = Duration::from_secs(30 * 60);
/// Nix builds Keleustes from source.
const NIX_BUILD: Duration = Duration::from_secs(3 * 60 * 60);

/// `brew` for a process nobody watches. Its confirmation prompt is on by
/// default. Cleanup would delete the version that is still running. The
/// person's other Homebrew settings, such as which taps they trust, stand.
const BREW_ENV: [(&str, &str); 4] = [
    ("HOMEBREW_NO_ASK", "1"),
    ("HOMEBREW_NO_AUTO_UPDATE", "1"),
    ("HOMEBREW_NO_INSTALL_CLEANUP", "1"),
    ("HOMEBREW_NO_ENV_HINTS", "1"),
];

/// A program on this machine.
#[derive(Clone, Debug, PartialEq)]
pub struct Installed {
    pub component: Component,
    /// The path that keeps leading to the newest installed version: what to
    /// start after an update.
    pub path: PathBuf,
    /// What the file at `path` reports.
    pub version: Version,
    pub origin: Origin,
}

/// What is available for an [`Installed`] program.
#[derive(Clone, Debug, PartialEq)]
pub enum Available {
    Current,
    /// [`install`] can move to it.
    Update(Version),
    /// There is a newer release, and the person installs it.
    Manual {
        version: Version,
        why: String,
        command: String,
    },
}

#[derive(Clone, Debug, PartialEq)]
pub struct Outcome {
    pub from: Version,
    pub to: Version,
    /// The verified asset, for the audit trail (release binaries only).
    pub sha256: String,
}

fn s(p: &Path) -> String {
    p.to_string_lossy().into_owned()
}

fn argv(parts: &[&str]) -> Vec<String> {
    parts.iter().map(|p| p.to_string()).collect()
}

/// The version the file at `path` reports, or why there is none.
async fn version_of(sys: &dyn Sys, path: &Path) -> Result<Version> {
    let cmd = [s(path), "--version".into()];
    let mut tries = 0;
    let ran = loop {
        match sys.run(&cmd, &[], QUICK).await {
            // A child another thread is starting may briefly hold the file
            // just written ("text file busy").
            Err(e) if tries < 20 && format!("{e:#}").contains("os error 26") => {
                tries += 1;
                tokio::time::sleep(Duration::from_millis(50)).await;
            }
            r => break r?,
        }
    };
    if !ran.ok() {
        bail!("{} does not run: {}", path.display(), ran.last_line());
    }
    version_in(&ran.out).ok_or_else(|| anyhow!("{} reports no release version", path.display()))
}

/// Looks at the program at `path` (a PATH entry, a link or the file itself).
/// Fails for a build that reports no version: a development build is left
/// alone.
pub async fn inspect(sys: &dyn Sys, component: Component, path: &Path) -> Result<Installed> {
    let exe = origin::resolve(path);
    let version = version_of(sys, &exe).await?;
    let origin = origin::detect(sys, component, &exe, &version).await;
    let path = origin.current(component, &exe, sys.os());
    // Found through an old versioned path: what counts is what is installed.
    let version = if path == exe || origin::resolve(&path) == exe {
        version
    } else {
        version_of(sys, &path).await?
    };
    Ok(Installed {
        component,
        path,
        version,
        origin,
    })
}

async fn must(sys: &dyn Sys, cmd: &[String], env: &[(&str, &str)], t: Duration) -> Result<Ran> {
    let ran = sys.run(cmd, env, t).await?;
    if !ran.ok() {
        bail!("{} failed: {}", cmd.join(" "), ran.last_line());
    }
    Ok(ran)
}

fn newer(i: &Installed, v: Version) -> Option<Version> {
    (v.stable() && v > i.version).then_some(v)
}

fn scoop_exe(sys: &dyn Sys, root: &Path) -> String {
    let name = if sys.os() == "windows" {
        "scoop.cmd"
    } else {
        "scoop"
    };
    s(&root.join("shims").join(name))
}

/// Fetches the catalogue of `i`'s package manager. One call serves every
/// program from the same one ([`Origin::catalogue`]).
pub async fn refresh(sys: &dyn Sys, i: &Installed) -> Result<()> {
    match &i.origin {
        Origin::Brew { prefix } => {
            let brew = s(&prefix.join("bin/brew"));
            let cmd = argv(&[&brew, "update", "--quiet"]);
            must(sys, &cmd, &BREW_ENV, REFRESH).await?;
        }
        Origin::Scoop { root } => {
            must(sys, &[scoop_exe(sys, root), "update".into()], &[], REFRESH).await?;
        }
        _ => {}
    }
    Ok(())
}

/// The next version of `i`. Homebrew and Scoop offer what their catalogue
/// holds ([`refresh`]), which may trail the GitHub release by an hour.
pub async fn available(sys: &dyn Sys, i: &Installed) -> Result<Available> {
    let c = i.component;
    let (next, held) = match &i.origin {
        Origin::Brew { prefix } => {
            let brew = s(&prefix.join("bin/brew"));
            let formula = format!("{TAP}/{}", c.package());
            let info = argv(&[&brew, "info", "--json=v2", "--formula", &formula]);
            let ran = must(sys, &info, &BREW_ENV, QUICK).await?;
            let v: Value = ran
                .out
                .find('{')
                .and_then(|at| {
                    serde_json::Deserializer::from_str(&ran.out[at..])
                        .into_iter()
                        .next()
                })
                .and_then(Result::ok)
                .unwrap_or_default();
            let f = &v["formulae"][0];
            let next = f["versions"]["stable"]
                .as_str()
                .and_then(Version::parse)
                .ok_or_else(|| anyhow!("brew reports no version for {formula}"))?;
            let held = f["pinned"]
                .as_bool()
                .unwrap_or(false)
                .then(|| ("pinned in Homebrew", format!("brew unpin {}", c.package())));
            (next, held)
        }
        Origin::Scoop { root } => {
            let read = |p: PathBuf| -> Option<Value> {
                serde_json::from_slice(&std::fs::read(p).ok()?).ok()
            };
            let manifest = root
                .join("buckets")
                .join(BUCKET)
                .join("bucket")
                .join(format!("{}.json", c.package()));
            let next = read(manifest)
                .and_then(|m| Version::parse(m["version"].as_str()?))
                .ok_or_else(|| anyhow!("the Scoop bucket has no version for {}", c.package()))?;
            let install = root.join("apps").join(c.package());
            let held = read(install.join("current/install.json"))
                .is_some_and(|i| i["hold"].as_bool().unwrap_or(false))
                .then(|| ("held in Scoop", format!("scoop unhold {}", c.package())));
            (next, held)
        }
        Origin::Nix { .. } | Origin::Release { .. } => (release::latest(sys, c).await?, None),
        Origin::Other { why, command } => {
            let next = release::latest(sys, c).await?;
            return Ok(match newer(i, next) {
                Some(version) => Available::Manual {
                    version,
                    why: why.clone(),
                    command: command.clone(),
                },
                None => Available::Current,
            });
        }
    };
    Ok(match (newer(i, next), held) {
        (None, _) => Available::Current,
        (Some(version), Some((why, command))) => Available::Manual {
            version,
            why: why.into(),
            command,
        },
        (Some(version), None) => Available::Update(version),
    })
}

/// Moves `i` to `to`, then checks that the version on disk is at least that.
/// Call it holding [`crate::lock`]. The program may have been updated since
/// `i` was read (Keleustes and its broker share a formula): that is success.
pub async fn install(sys: &dyn Sys, i: &Installed, to: &Version) -> Result<Outcome> {
    let c = i.component;
    if !to.stable() {
        bail!("{to} is not a stable release");
    }
    let from = version_of(sys, &i.path).await?;
    if *to < from {
        bail!("{} {from} is installed; {to} is older", c.label());
    }
    let mut sha256 = String::new();
    if *to > from {
        match &i.origin {
            Origin::Brew { prefix } => {
                let brew = s(&prefix.join("bin/brew"));
                let formula = format!("{TAP}/{}", c.package());
                let cmd = argv(&[&brew, "upgrade", "--formula", &formula]);
                must(sys, &cmd, &BREW_ENV, INSTALL).await?;
            }
            Origin::Scoop { root } => {
                let cmd = [scoop_exe(sys, root), "update".into(), c.package().into()];
                must(sys, &cmd, &[], INSTALL).await?;
            }
            Origin::Nix { entry, .. } => {
                let cmd = origin::nix_argv(&["profile", "upgrade", entry]);
                must(sys, &cmd, &[], NIX_BUILD).await?;
            }
            Origin::Release { asset } => {
                sha256 = from_release(sys, c, asset, &i.path, to).await?;
            }
            Origin::Other { why, .. } => bail!("{} is not updated here: {why}", c.label()),
        }
    }
    let now = version_of(sys, &i.path).await?;
    if now < *to {
        bail!("the update ran, but {} is still {now}, not {to}", c.label());
    }
    Ok(Outcome {
        from,
        to: now,
        sha256,
    })
}

/// Puts the next version in Scoop's cache, so applying it later is quick.
/// Best effort: applying it downloads what is missing.
pub async fn prefetch(sys: &dyn Sys, i: &Installed) {
    if let Origin::Scoop { root } = &i.origin {
        let name = format!("{BUCKET}/{}", i.component.package());
        let cmd = [scoop_exe(sys, root), "download".into(), name];
        let _ = sys.run(&cmd, &[], INSTALL).await;
    }
}

async fn from_release(
    sys: &dyn sys::Sys,
    c: Component,
    asset: &str,
    dest: &Path,
    to: &Version,
) -> Result<String> {
    /// Removes the download unless it became the binary.
    struct Staged(PathBuf);
    impl Drop for Staged {
        fn drop(&mut self) {
            let _ = std::fs::remove_file(&self.0);
        }
    }
    let sums = release::signed_checksums(sys, c, to).await?;
    let want = release::expected_sha256(&sums, asset)
        .ok_or_else(|| anyhow!("{} {to} has no {asset}", c.label()))?;
    let staged = Staged(swap::staged_path(dest));
    let url = format!("{}/{asset}", release::base(sys, c, to));
    let got = sys.download(&url, &staged.0).await?;
    if got != want {
        bail!("checksum mismatch for {asset}: expected {want}, got {got}");
    }
    swap::make_executable(&staged.0)?;
    // The signature covers the file names and hashes, not the version: the
    // binary itself says which release it is.
    let is = version_of(sys, &staged.0)
        .await
        .context("the downloaded release failed its check")?;
    if is != *to {
        bail!("the release published as {to} is really {is}");
    }
    swap::replace(&staged.0, dest)?;
    Ok(got)
}

#[cfg(test)]
mod tests;
