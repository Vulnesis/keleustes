//! The closed set of readiness fixes, run on the machine they are for: by
//! Keleustes on its own machine, or by a reporter (kls-broker, a satellite
//! Keleustes) when main asks. Each fix is a fixed argv (no shell) with
//! checked arguments; anything else is refused.
//!
//! A reporter machine can refuse every fix with
//! `KELEUSTES_READINESS_FIXES=off`.

use anyhow::{Context, Result, anyhow, bail};
use serde_json::Value;
use std::path::{Path, PathBuf};
use std::time::Duration;

const T: Duration = Duration::from_secs(60);

/// The fixes there are.
pub const FIXES: &[&str] = &[
    "git_config",
    "enable_signing",
    "ssh_keygen",
    "upload_signing_key",
    "allowed_signers",
    "install_hook",
    "install_library",
];

/// git config keys a fix may set.
const KEYS: &[&str] = &[
    "user.name",
    "user.email",
    "user.signingkey",
    "commit.gpgsign",
    "tag.gpgsign",
    "gpg.format",
    "gpg.ssh.allowedSignersFile",
];

/// Whether this machine runs fixes asked for from elsewhere.
pub fn remote_fixes_allowed() -> bool {
    !matches!(
        std::env::var("KELEUSTES_READINESS_FIXES")
            .unwrap_or_default()
            .to_ascii_lowercase()
            .as_str(),
        "off" | "0" | "false" | "no"
    )
}

fn arg<'a>(a: &'a Value, k: &str) -> Result<&'a str> {
    let v = a[k]
        .as_str()
        .ok_or_else(|| anyhow!("fix argument {k} missing"))?;
    if v.contains('\n') || v.contains('\0') {
        bail!("fix argument {k} is not one line");
    }
    if v.starts_with('-') {
        bail!("fix argument {k} may not start with '-'");
    }
    Ok(v)
}

/// A home-relative ".pub" path that exists.
fn pubkey(s: &str) -> Result<PathBuf> {
    let p = crate::machine::expand(s);
    if p.extension().is_none_or(|e| e != "pub") {
        bail!("{s} is not a public key file");
    }
    if !p.is_file() {
        bail!("{s} does not exist");
    }
    Ok(p)
}

/// A forge host name, optionally with a port.
pub fn valid_host(s: &str) -> bool {
    let (name, port) = match s.rsplit_once(':') {
        Some((n, p)) => (n, Some(p)),
        None => (s, None),
    };
    port.is_none_or(|p| !p.is_empty() && p.len() <= 5 && p.chars().all(|c| c.is_ascii_digit()))
        && !name.is_empty()
        && name.len() <= 253
        && name.split('.').all(|l| {
            !l.is_empty()
                && l.len() <= 63
                && !l.starts_with('-')
                && !l.ends_with('-')
                && l.chars().all(|c| c.is_ascii_alphanumeric() || c == '-')
        })
}

async fn run(program: &Path, args: &[&str], env: &[(&str, &str)]) -> Result<String> {
    let mut cmd = tokio::process::Command::new(program);
    cmd.args(args)
        .envs(env.iter().copied())
        .env("GIT_TERMINAL_PROMPT", "0")
        .env("GH_PROMPT_DISABLED", "1")
        .env("NO_COLOR", "1")
        .stdin(std::process::Stdio::null())
        .kill_on_drop(true);
    let out = tokio::time::timeout(T, cmd.output())
        .await
        .map_err(|_| anyhow!("{} timed out", program.display()))?
        .with_context(|| format!("run {}", program.display()))?;
    let text = format!(
        "{}{}",
        String::from_utf8_lossy(&out.stdout),
        String::from_utf8_lossy(&out.stderr)
    );
    if !out.status.success() {
        bail!("{} failed: {}", program.display(), text.trim());
    }
    Ok(text.trim().chars().take(2000).collect())
}

fn git() -> Result<PathBuf> {
    crate::git::program().ok_or_else(|| anyhow!("git is not installed"))
}

/// A forge CLI: `$KELEUSTES_GH` / `$KELEUSTES_GLAB`, else found on PATH.
fn cli(name: &str) -> Result<PathBuf> {
    let var = format!("KELEUSTES_{}", name.to_ascii_uppercase());
    if let Ok(p) = std::env::var(&var)
        && !p.is_empty()
    {
        return Ok(PathBuf::from(p));
    }
    crate::which(name).ok_or_else(|| anyhow!("{name} is not installed"))
}

async fn git_config(scope: &str, repo: &str, key: &str, value: Option<&str>) -> Result<String> {
    if !KEYS.iter().any(|k| k.eq_ignore_ascii_case(key)) {
        bail!("git config {key} is not a readiness fix");
    }
    let git = git()?;
    let dir = crate::machine::expand(repo);
    let mut args: Vec<&str> = Vec::new();
    let dir_s = dir.to_string_lossy().into_owned();
    match scope {
        "global" => args.extend(["config", "--global"]),
        "local" => {
            if !crate::walk::is_repo(&dir) {
                bail!("{repo} is not a repository");
            }
            args.extend(["-C", &dir_s, "config", "--local"]);
        }
        other => bail!("git config scope {other}"),
    }
    match value {
        Some(v) => args.extend([key, v]),
        None => args.extend(["--unset", key]),
    }
    run(&git, &args, &[]).await
}

/// Runs fix `fix` with `args`; returns what it printed.
pub async fn apply(fix: &str, a: &Value) -> Result<String> {
    match fix {
        "install_hook" => crate::hookfix::install(a).await,
        "install_library" => crate::harness::install(a),
        "git_config" => {
            let scope = arg(a, "scope")?;
            let repo = a["repo"].as_str().unwrap_or("");
            let key = arg(a, "key")?;
            if a["unset"].as_bool().unwrap_or(false) {
                git_config(scope, repo, key, None).await
            } else {
                git_config(scope, repo, key, Some(arg(a, "value")?)).await
            }
        }
        "enable_signing" => {
            let scope = arg(a, "scope")?;
            let repo = a["repo"].as_str().unwrap_or("");
            let key = pubkey(arg(a, "key")?)?;
            let key = key.to_string_lossy().into_owned();
            let mut out = Vec::new();
            out.push(git_config(scope, repo, "gpg.format", Some("ssh")).await?);
            out.push(git_config(scope, repo, "user.signingkey", Some(&key)).await?);
            out.push(git_config(scope, repo, "commit.gpgsign", Some("true")).await?);
            if scope == "global" {
                out.push(git_config(scope, repo, "tag.gpgsign", Some("true")).await?);
            }
            Ok(out.join("\n"))
        }
        "ssh_keygen" => {
            let path = crate::machine::expand(arg(a, "path")?);
            let comment = arg(a, "comment")?;
            if path.exists() || path.with_extension("pub").exists() {
                bail!("{} already exists", path.display());
            }
            if let Some(d) = path.parent() {
                std::fs::create_dir_all(d)?;
            }
            let keygen =
                crate::which("ssh-keygen").ok_or_else(|| anyhow!("ssh-keygen is not installed"))?;
            let p = path.to_string_lossy().into_owned();
            run(
                &keygen,
                &["-q", "-t", "ed25519", "-C", comment, "-N", "", "-f", &p],
                &[],
            )
            .await
        }
        "upload_signing_key" => {
            let host = arg(a, "host")?;
            if !valid_host(host) {
                bail!("{host} is not a host");
            }
            let key = pubkey(arg(a, "key")?)?;
            let key = key.to_string_lossy().into_owned();
            let title = "git signing (keleustes)";
            match arg(a, "cli")? {
                "gh" => {
                    run(
                        &cli("gh")?,
                        &[
                            "ssh-key", "add", &key, "--type", "signing", "--title", title,
                        ],
                        &[("GH_HOST", host)],
                    )
                    .await
                }
                "glab" => {
                    run(
                        &cli("glab")?,
                        &[
                            "ssh-key",
                            "add",
                            &key,
                            "--title",
                            title,
                            "--usage-type",
                            "signing",
                        ],
                        &[("GITLAB_HOST", host)],
                    )
                    .await
                }
                other => bail!("cannot upload a signing key with {other}"),
            }
        }
        "allowed_signers" => {
            let email = arg(a, "email")?;
            let key = std::fs::read_to_string(pubkey(arg(a, "key")?)?)?;
            let key = key.lines().next().unwrap_or("").trim();
            if crate::keys::ssh_fingerprint(key).is_none() {
                bail!("not an SSH public key");
            }
            let file = crate::machine::expand(arg(a, "file")?);
            let line = format!("{email} namespaces=\"git\" {key}");
            let old = std::fs::read_to_string(&file).unwrap_or_default();
            if !old.lines().any(|l| l.trim() == line) {
                if let Some(d) = file.parent() {
                    std::fs::create_dir_all(d)?;
                }
                let mut text = old;
                if !text.is_empty() && !text.ends_with('\n') {
                    text.push('\n');
                }
                text.push_str(&line);
                text.push('\n');
                std::fs::write(&file, text)?;
            }
            let f = file.to_string_lossy().into_owned();
            git_config("global", "", "gpg.ssh.allowedSignersFile", Some(&f)).await
        }
        other => bail!("unknown fix {other:?}"),
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    #[tokio::test]
    async fn refuses_unknown_fixes_keys_and_flags() {
        assert!(apply("rm_rf", &json!({})).await.is_err());
        let e = apply(
            "git_config",
            &json!({ "scope": "global", "key": "core.sshCommand", "value": "evil" }),
        )
        .await;
        assert!(e.unwrap_err().to_string().contains("not a readiness fix"));
        let e = apply(
            "enable_signing",
            &json!({ "scope": "global", "key": "/etc/passwd" }),
        )
        .await;
        assert!(e.unwrap_err().to_string().contains("not a public key"));
        let e = apply(
            "ssh_keygen",
            &json!({ "path": "-oProxyCommand=x", "comment": "c" }),
        )
        .await;
        assert!(e.unwrap_err().to_string().contains("start with '-'"));
        assert!(valid_host("github.com") && valid_host("git.example.com:8443"));
        assert!(
            !valid_host("evil host")
                && !valid_host("-x.com")
                && !valid_host("a.com:")
                && !valid_host("")
        );
    }
}
