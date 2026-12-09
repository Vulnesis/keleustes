//! Updates for the Vulnesis programs on one machine (docs/updates.md):
//! Keleustes, kls-broker, belai and the Vulnesis CLI.
//!
//! Each binary is updated through the channel **it** was installed from
//! ([`origin`]), found from its own path: having `brew` on PATH says nothing
//! about where a binary came from. A binary from anywhere else (cargo, a
//! distribution package, NixOS, a directory this user cannot write) is never
//! replaced; the person is told what to run.
//!
//! - Homebrew and Scoop do the work themselves and decide which version there
//!   is. A pinned or held package stays where it is.
//! - A Nix profile entry is upgraded when it follows the `release` branch.
//! - A GitHub release binary is replaced only by an asset whose
//!   `checksums.txt` carries a valid signature by the pinned key, whose
//!   SHA-256 matches, and which itself reports the version asked for, so an
//!   old signed release cannot be passed off as a new one.
//!
//! Versions only go up, and only to stable releases. Nothing here restarts a
//! program: the old process keeps running until its owner relaunches it.
//! Commands run from an argv with no shell and never through `sudo`.

pub mod component;
pub mod lock;
pub mod origin;
pub mod release;
pub mod swap;
pub mod sys;
pub mod update;
pub mod version;

pub use component::Component;
pub use origin::Origin;
pub use sys::{Ran, RealSys, Sys};
pub use update::{Available, Installed, Outcome, available, inspect, install, prefetch, refresh};
pub use version::Version;

use std::path::PathBuf;
use std::sync::OnceLock;

/// This process's own binary as it was at start. Call it first thing in
/// `main`: once the file is replaced, Linux names the old one.
pub fn own_exe() -> Option<PathBuf> {
    static EXE: OnceLock<Option<PathBuf>> = OnceLock::new();
    EXE.get_or_init(|| {
        let exe = std::env::current_exe().ok()?;
        Some(origin::resolve(&exe))
    })
    .clone()
}
