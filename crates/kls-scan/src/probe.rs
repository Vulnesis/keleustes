//! Which catalogue programs this machine has, and whether its forge CLIs
//! are signed in to the forges its repositories use.

use kls_proto::v1 as pb;
use std::path::PathBuf;
use std::time::Duration;

use crate::catalog::{TOOLS, ToolSpec};
use crate::exec::{run, version_in};

const T: Duration = Duration::from_secs(5);
const AUTH_T: Duration = Duration::from_secs(15);

/// Every catalogue tool found on PATH, with its version.
pub async fn tools() -> Vec<pb::ReadinessTool> {
    let found: Vec<(&'static ToolSpec, &'static str, PathBuf)> = TOOLS
        .iter()
        .filter_map(|t| {
            t.bins
                .iter()
                .find_map(|b| crate::which::which(b).map(|p| (t, *b, p)))
        })
        .collect();
    let mut tools = Vec::with_capacity(found.len());
    // Eight version probes at a time. Plain futures (not a stream of
    // closures) keep the caller's future Send.
    for chunk in found.chunks(8) {
        let futs: Vec<_> = chunk
            .iter()
            .map(|(t, bin, path)| probe_tool(t, bin, path))
            .collect();
        tools.extend(futures::future::join_all(futs).await);
    }
    tools.sort_by(|a, b| a.name.cmp(&b.name));
    tools
}

async fn probe_tool(
    t: &'static ToolSpec,
    bin: &'static str,
    path: &std::path::Path,
) -> pb::ReadinessTool {
    let version = match run(path, t.version_args, None, T).await {
        Some(o) => {
            let v = version_in(&o.stdout);
            if v.is_empty() {
                version_in(&o.stderr)
            } else {
                v
            }
        }
        None => String::new(),
    };
    pb::ReadinessTool {
        name: if bin == t.bins[0] {
            t.id.to_string()
        } else {
            format!("{}:{bin}", t.id)
        },
        path: crate::machine::home_rel(path),
        version,
    }
}

/// Programs looked for besides the catalogue, at most.
pub const MAX_EXTRA: usize = 50;

/// Whether `s` is a program name to look up on PATH: no folder, no
/// arguments.
pub fn bare_program(s: &str) -> bool {
    (1..=64).contains(&s.len())
        && s.as_bytes()[0].is_ascii_alphanumeric()
        && s.bytes()
            .all(|b| b.is_ascii_alphanumeric() || matches!(b, b'.' | b'_' | b'+' | b'-'))
}

/// The entries of `list` ("name|program") to look for besides the
/// catalogue: well formed, and not a name the catalogue has.
pub fn extra(list: &[String]) -> Vec<String> {
    list.iter()
        .filter(|e| {
            e.split_once('|').is_some_and(|(name, program)| {
                crate::catalog::by_id(tool_id(name)).is_none()
                    && (1..=64).contains(&name.len())
                    && name
                        .bytes()
                        .all(|b| b.is_ascii_lowercase() || b.is_ascii_digit() || b == b'-')
                    && bare_program(program)
            })
        })
        .take(MAX_EXTRA)
        .cloned()
        .collect()
}

/// The programs of `extra` found on PATH. They are never run, so they have
/// no version.
pub fn present(extra: &[String]) -> Vec<pb::ReadinessTool> {
    extra
        .iter()
        .filter_map(|e| e.split_once('|'))
        .filter_map(|(name, program)| {
            Some(pb::ReadinessTool {
                name: name.into(),
                path: crate::machine::home_rel(&crate::which::which(program)?),
                version: String::new(),
            })
        })
        .collect()
}

/// The tool id of a [`pb::ReadinessTool`] name ("gpg:gpg2" → "gpg").
pub fn tool_id(name: &str) -> &str {
    name.split(':').next().unwrap_or(name)
}

/// Sign-in state of the forge CLI for each `(forge, host)`.
pub async fn forge_clis(hosts: &[(String, String)]) -> Vec<pb::ReadinessForgeCli> {
    let tea_list = std::sync::OnceLock::<Option<String>>::new();
    let mut out = Vec::new();
    for (forge, host) in hosts {
        let cli = match forge.as_str() {
            "github" => "gh",
            "gitlab" => "glab",
            "gitea" | "forgejo" | "codeberg" => "tea",
            _ => continue,
        };
        let env = format!("KELEUSTES_{}", cli.to_ascii_uppercase());
        let program = std::env::var(&env)
            .ok()
            .filter(|p| !p.is_empty())
            .map(PathBuf::from)
            .or_else(|| crate::which::which(cli));
        let mut row = pb::ReadinessForgeCli {
            cli: cli.into(),
            host: host.clone(),
            ..Default::default()
        };
        let Some(program) = program else {
            row.note = "not installed".into();
            out.push(row);
            continue;
        };
        row.version = run(&program, &["--version"], None, T)
            .await
            .map(|o| version_in(&o.stdout))
            .unwrap_or_default();
        match cli {
            "gh" | "glab" => {
                match run(
                    &program,
                    &["auth", "status", "--hostname", host],
                    None,
                    AUTH_T,
                )
                .await
                {
                    Some(o) => {
                        let text = format!("{}\n{}", o.stdout, o.stderr);
                        row.signed_in =
                            o.ok && !text.contains("not logged") && !text.contains("No token");
                        row.account = account_in(&text);
                        if !row.signed_in {
                            row.note = "not signed in".into();
                        }
                    }
                    None => row.note = "auth status timed out".into(),
                }
            }
            _ => {
                if tea_list.get().is_none() {
                    let l = run(
                        &program,
                        &["login", "list", "--output", "simple"],
                        None,
                        AUTH_T,
                    )
                    .await
                    .filter(|o| o.ok)
                    .map(|o| o.stdout);
                    let _ = tea_list.set(l);
                }
                let listed = tea_list.get().cloned().flatten().unwrap_or_default();
                // simple output: name url ssh-host user default
                let line = listed.lines().find(|l| {
                    l.split_whitespace().any(|w| {
                        w.trim_end_matches('/').ends_with(&format!("//{host}")) || w == host
                    })
                });
                row.signed_in = line.is_some();
                row.account = line
                    .and_then(|l| l.split_whitespace().nth(3))
                    .unwrap_or("")
                    .to_string();
                if !row.signed_in {
                    row.note = "no tea login for this host".into();
                }
            }
        }
        out.push(row);
    }
    out
}

/// The account name in `gh`/`glab auth status` output.
pub fn account_in(text: &str) -> String {
    for l in text.lines() {
        let l = l.trim().trim_start_matches(['✓', '-', '!', 'X', '✗', ' ']);
        // gh ≥ 2.40: "Logged in to github.com account octocat (keyring)"
        if let Some(rest) = l.split(" account ").nth(1) {
            return rest.split_whitespace().next().unwrap_or("").to_string();
        }
        // older gh and glab: "Logged in to gitlab.com as octocat (...)"
        if l.starts_with("Logged in to")
            && let Some(rest) = l.split(" as ").nth(1)
        {
            return rest.split_whitespace().next().unwrap_or("").to_string();
        }
    }
    String::new()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn accounts_from_auth_status() {
        assert_eq!(
            account_in(
                "github.com\n  ✓ Logged in to github.com account octocat (keyring)\n  - Active account: true"
            ),
            "octocat"
        );
        assert_eq!(
            account_in(
                "gitlab.com\n  ✓ Logged in to gitlab.com as ada (/home/a/.config/glab-cli/config.yml)"
            ),
            "ada"
        );
        assert_eq!(account_in("You are not logged into any GitHub hosts."), "");
    }

    #[test]
    fn tool_ids() {
        assert_eq!(tool_id("gpg:gpg2"), "gpg");
        assert_eq!(tool_id("semgrep"), "semgrep");
    }

    #[test]
    fn extra_tools_are_bare_names_the_catalogue_lacks() {
        let list = ["x|sh", "gh|gh", "x|/bin/sh", "x|-sh", "x|a b", "X|sh", "x"];
        let extra = extra(&list.map(String::from));
        assert_eq!(extra, ["x|sh"]);
        let many: Vec<String> = (0..60).map(|i| format!("t{i}|sh")).collect();
        assert_eq!(super::extra(&many).len(), MAX_EXTRA);
        #[cfg(unix)]
        assert_eq!(present(&extra)[0].name, "x");
        assert!(present(&["x|kls-nope-bin".into()]).is_empty());
    }
}
