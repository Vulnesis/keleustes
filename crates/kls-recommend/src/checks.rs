//! Checks a rule's hook runs as a script (`script: <name>`) instead of
//! picking a command: the built-in ones, replaced or extended by
//! `git-hooks/<name>.sh` in the library folder. A check is the body of a
//! POSIX `sh` script. It gets the hook's arguments and standard input, and
//! a non-zero exit stops the commit or push.

use anyhow::{Result, bail};
use std::path::Path;

/// The library folder (beside `recommendations/`).
pub const DIR: &str = "git-hooks";
pub const KIND: &str = "git_hook";

/// `install_hook` takes 32 KiB for the whole hook.
const MAX: usize = 24 * 1024;

pub const BUILTIN: &[(&str, &str)] = &[
    ("signed-message", include_str!("checks/signed-message.sh")),
    ("signed-commits", include_str!("checks/signed-commits.sh")),
    ("vex-with-fix", include_str!("checks/vex-with-fix.sh")),
];

pub fn valid_name(n: &str) -> bool {
    !n.is_empty()
        && n.len() <= 50
        && n.chars()
            .all(|c| c.is_ascii_lowercase() || c.is_ascii_digit() || c == '-')
}

/// Refuses a check that could not run inside a hook.
pub fn check(name: &str, text: &str) -> Result<()> {
    if !valid_name(name) {
        bail!("check name {name:?} must be 1-50 of a-z, 0-9 and -");
    }
    if text.trim().is_empty() {
        bail!("check {name} is empty");
    }
    if text.len() > MAX {
        bail!("check {name} is over {} KiB", MAX / 1024);
    }
    if text.contains('\0') {
        bail!("check {name} is not text");
    }
    Ok(())
}

/// The text of check `name`: the file in `dir` (the `git-hooks` folder),
/// else the built-in one.
pub fn text(name: &str, dir: Option<&Path>) -> Result<String> {
    if !valid_name(name) {
        bail!("check name {name:?} must be 1-50 of a-z, 0-9 and -");
    }
    if let Some(t) = dir.and_then(|d| std::fs::read_to_string(d.join(format!("{name}.sh"))).ok()) {
        check(name, &t)?;
        return Ok(t);
    }
    match BUILTIN.iter().find(|(n, _)| *n == name) {
        Some((_, t)) => Ok((*t).to_string()),
        None => bail!("there is no check {name}: add {DIR}/{name}.sh"),
    }
}

#[cfg(all(test, unix))]
mod tests;
