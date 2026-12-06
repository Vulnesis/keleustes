//! Reads one repository with the `git` binary: HEAD, branches, remotes,
//! effective identity and signing config, recent commits with their
//! signature status, and linked worktrees.

use kls_proto::v1 as pb;
use std::path::{Path, PathBuf};
use std::time::Duration;

use crate::exec::run;

const T: Duration = Duration::from_secs(15);
/// Remote URLs and branch names longer than this are cut.
const MAX_STR: usize = 300;
/// Local branches kept per repository.
const MAX_BRANCHES: usize = 200;

/// The config keys readiness reads, as a `--get-regexp` pattern.
const CONFIG_KEYS: &str = r"^(user\.(name|email|signingkey)|commit\.gpgsign|tag\.gpgsign|gpg\.format|gpg\.ssh\.allowedsignersfile)$";

/// The git program (`$KELEUSTES_GIT` overrides it, as in kls-forge).
pub fn program() -> Option<PathBuf> {
    match std::env::var("KELEUSTES_GIT") {
        Ok(p) if !p.is_empty() => Some(PathBuf::from(p)),
        _ => crate::which::which("git"),
    }
}

/// Reads the repository at `dir`. `commits` is how many recent commits to
/// list (0 for none).
pub async fn read_repo(git: &Path, dir: &Path, commits: usize) -> pb::ReadinessRepo {
    let g = |args: Vec<String>| {
        let git = git.to_path_buf();
        let dir = dir.to_path_buf();
        async move {
            let a: Vec<&str> = args.iter().map(String::as_str).collect();
            run(&git, &a, Some(&dir), T).await
        }
    };
    let s = |v: &[&str]| v.iter().map(|x| x.to_string()).collect::<Vec<_>>();
    let log_format = "--format=%H%x1f%ae%x1f%ce%x1f%G?%x1f%GK%x1f%ct%x1e".to_string();
    let n = format!("-n{}", commits.max(1));
    let (head, branch, refs, remotes, config, status, log, hooks_dir, hooks_path) = tokio::join!(
        g(s(&["rev-parse", "--verify", "-q", "HEAD"])),
        g(s(&["symbolic-ref", "-q", "--short", "HEAD"])),
        g(s(&[
            "for-each-ref",
            "--format=%(refname:short)%1f%(objectname)%1f%(upstream:short)%1f%(upstream:track,nobracket)",
            "refs/heads",
        ])),
        g(s(&["remote", "-v"])),
        g(s(&["config", "-z", "--get-regexp", CONFIG_KEYS])),
        g(s(&["status", "--porcelain", "--untracked-files=no"])),
        async {
            if commits == 0 {
                None
            } else {
                g(vec!["log".into(), n.clone(), log_format.clone()]).await
            }
        },
        g(s(&["rev-parse", "--git-path", "hooks"])),
        g(s(&["config", "--get", "core.hooksPath"])),
    );
    let ok = |o: Option<crate::exec::Out>| o.filter(|o| o.ok).map(|o| o.stdout);
    let branch = ok(branch).map(|b| b.trim().to_string()).unwrap_or_default();
    let hooks_path = ok(hooks_path)
        .map(|h| h.trim().to_string())
        .unwrap_or_default();
    // Relative to the working tree when git prints a relative path.
    let hooks_dir = ok(hooks_dir)
        .map(|h| h.trim().to_string())
        .filter(|h| !h.is_empty())
        .map(|h| dir.join(h));
    let context = {
        let dir = dir.to_path_buf();
        let hooks_path = hooks_path.clone();
        tokio::task::spawn_blocking(move || {
            crate::context::read_repo(&dir, hooks_dir.as_deref(), &hooks_path)
        })
        .await
        .ok()
    };
    pb::ReadinessRepo {
        path: crate::machine::home_rel(dir),
        worktree: std::fs::symlink_metadata(dir.join(".git")).is_ok_and(|m| m.is_file()),
        head: ok(head).map(|h| h.trim().to_string()).unwrap_or_default(),
        detached: branch.is_empty(),
        branch,
        dirty: ok(status).is_some_and(|s| !s.trim().is_empty()),
        branches: ok(refs).map(|s| parse_branches(&s)).unwrap_or_default(),
        remotes: ok(remotes).map(|s| parse_remotes(&s)).unwrap_or_default(),
        git: Some(config_from(&ok(config).unwrap_or_default())),
        commits: ok(log).map(|s| parse_log(&s)).unwrap_or_default(),
        ci: crate::ci::read_repo(dir),
        context,
    }
}

/// Global git config (outside any repository).
pub async fn global_config(git: &Path) -> pb::ReadinessGitConfig {
    let out = run(
        git,
        &["config", "--global", "-z", "--get-regexp", CONFIG_KEYS],
        None,
        T,
    )
    .await;
    config_from(&out.filter(|o| o.ok).map(|o| o.stdout).unwrap_or_default())
}

/// Linked worktrees of the repository at `dir`, other than itself.
pub async fn worktrees(git: &Path, dir: &Path) -> Vec<PathBuf> {
    let Some(out) = run(git, &["worktree", "list", "--porcelain"], Some(dir), T)
        .await
        .filter(|o| o.ok)
    else {
        return Vec::new();
    };
    let me = std::fs::canonicalize(dir).unwrap_or_else(|_| dir.to_path_buf());
    out.stdout
        .lines()
        .filter_map(|l| l.strip_prefix("worktree "))
        .map(PathBuf::from)
        .filter(|p| std::fs::canonicalize(p).unwrap_or_else(|_| p.clone()) != me && p.exists())
        .collect()
}

fn cut(s: &str) -> String {
    s.chars().take(MAX_STR).collect()
}

pub fn parse_branches(s: &str) -> Vec<pb::ReadinessBranch> {
    s.lines()
        .filter_map(|l| {
            let f: Vec<&str> = l.split('\x1f').collect();
            let name = *f.first()?;
            if name.is_empty() {
                return None;
            }
            let track = f.get(3).copied().unwrap_or("");
            let num = |word: &str| {
                track
                    .split(',')
                    .map(str::trim)
                    .find_map(|p| p.strip_prefix(word))
                    .and_then(|n| n.trim().parse().ok())
                    .unwrap_or(0)
            };
            Some(pb::ReadinessBranch {
                name: cut(name),
                head: f.get(1).copied().unwrap_or("").to_string(),
                upstream: cut(f.get(2).copied().unwrap_or("")),
                ahead: num("ahead"),
                behind: num("behind"),
            })
        })
        .take(MAX_BRANCHES)
        .collect()
}

pub fn parse_remotes(s: &str) -> Vec<pb::ReadinessRemote> {
    let mut out: Vec<pb::ReadinessRemote> = Vec::new();
    for l in s.lines() {
        let mut f = l.split_whitespace();
        let (Some(name), Some(url)) = (f.next(), f.next()) else {
            continue;
        };
        if f.next() != Some("(fetch)") || out.iter().any(|r| r.name == name) {
            continue;
        }
        out.push(remote(name, url));
    }
    out
}

/// Whether a remote URL goes over SSH (scp-style or ssh://).
pub fn is_ssh(url: &str) -> bool {
    url.starts_with("ssh://")
        || url.starts_with("git+ssh://")
        || (!url.contains("://") && url.contains(':'))
}

/// Replaces SSH config aliases ("github-work" → "github.com") in the
/// remotes' hosts, as `ssh -G` resolves them (local config only, no
/// network), and works the forge out again.
pub async fn resolve_ssh_aliases(repos: &mut [pb::ReadinessRepo]) {
    let Some(ssh) = crate::which::which("ssh") else {
        return;
    };
    let mut hosts: Vec<String> = repos
        .iter()
        .flat_map(|r| r.remotes.iter())
        .filter(|m| is_ssh(&m.url) && !m.host.is_empty())
        .map(|m| m.host.clone())
        .collect();
    hosts.sort();
    hosts.dedup();
    let mut real = std::collections::HashMap::new();
    for h in hosts {
        // An option-looking host must never reach ssh as a flag.
        if h.starts_with('-') {
            continue;
        }
        let Some(out) = run(&ssh, &["-G", &h], None, Duration::from_secs(5))
            .await
            .filter(|o| o.ok)
        else {
            continue;
        };
        if let Some(name) = out
            .stdout
            .lines()
            .find_map(|l| l.strip_prefix("hostname "))
            .map(|n| n.trim().to_ascii_lowercase())
            .filter(|n| !n.is_empty() && *n != h)
        {
            real.insert(h, name);
        }
    }
    if real.is_empty() {
        return;
    }
    for m in repos.iter_mut().flat_map(|r| r.remotes.iter_mut()) {
        if is_ssh(&m.url)
            && let Some(name) = real.get(&m.host)
        {
            m.host = name.clone();
            m.forge = forge_of(name).into();
        }
    }
}

/// A remote with its credentials stripped and its forge worked out.
pub fn remote(name: &str, url: &str) -> pb::ReadinessRemote {
    let clean = strip_credentials(url);
    let (host, path) = host_and_path(&clean);
    let path = path.trim_matches('/').trim_end_matches(".git");
    let (owner, repo) = match path.rsplit_once('/') {
        Some((o, r)) => (o.to_string(), r.to_string()),
        None => (String::new(), path.to_string()),
    };
    pb::ReadinessRemote {
        name: cut(name),
        url: cut(&clean),
        forge: forge_of(&host).into(),
        host,
        owner,
        repo,
    }
}

/// Removes `user:password@` from URLs. scp-style `git@host:path` keeps its
/// user: it names the SSH account, not a secret.
pub fn strip_credentials(url: &str) -> String {
    if let Some((scheme, rest)) = url.split_once("://") {
        let (auth, tail) = match rest.find('/') {
            Some(i) => rest.split_at(i),
            None => (rest, ""),
        };
        if let Some((cred, host)) = auth.rsplit_once('@') {
            // ssh://git@host keeps a bare user; anything with a password
            // or an https user is dropped.
            if scheme.starts_with("ssh") && !cred.contains(':') {
                return format!("{scheme}://{cred}@{host}{tail}");
            }
            return format!("{scheme}://{host}{tail}");
        }
        return url.to_string();
    }
    url.to_string()
}

/// (lowercase host without port, path) of a remote URL.
fn host_and_path(url: &str) -> (String, String) {
    if let Some((_, rest)) = url.split_once("://") {
        let (auth, path) = match rest.find('/') {
            Some(i) => rest.split_at(i),
            None => (rest, ""),
        };
        let host = auth.rsplit('@').next().unwrap_or(auth);
        let host = host.split(':').next().unwrap_or(host);
        return (host.to_ascii_lowercase(), path.to_string());
    }
    // scp-like: [user@]host:path
    if let Some((left, path)) = url.split_once(':')
        && !left.contains('/')
    {
        let host = left.rsplit('@').next().unwrap_or(left);
        return (host.to_ascii_lowercase(), path.to_string());
    }
    (String::new(), url.to_string())
}

/// The forge a host most likely runs. Self-hosted forges with plain names
/// are matched later against the owner's forge connections.
pub fn forge_of(host: &str) -> &'static str {
    // A name with no dot is an SSH alias that did not resolve (or a
    // local name): not a forge Keleustes can reach.
    if !host.contains('.') {
        return "";
    }
    match host {
        // Gists are git repositories on github.com, not projects.
        "gist.github.com" => "",
        "github.com" | "ssh.github.com" => "github",
        "gitlab.com" | "altssh.gitlab.com" => "gitlab",
        "codeberg.org" => "codeberg",
        "bitbucket.org" | "altssh.bitbucket.org" => "bitbucket",
        "gitea.com" => "gitea",
        h if h.contains("github") => "github",
        h if h.contains("gitlab") => "gitlab",
        h if h.contains("forgejo") => "forgejo",
        h if h.contains("gitea") => "gitea",
        h if h.contains("bitbucket") => "bitbucket",
        _ => "",
    }
}

/// Parses `git config -z --get-regexp` output ("key\nvalue\0" records).
pub fn config_from(s: &str) -> pb::ReadinessGitConfig {
    let mut c = pb::ReadinessGitConfig::default();
    let truthy = |v: &str| {
        matches!(
            v.trim().to_ascii_lowercase().as_str(),
            "true" | "yes" | "on" | "1"
        )
    };
    for rec in s.split('\0') {
        let (k, v) = rec.split_once('\n').unwrap_or((rec, ""));
        match k.to_ascii_lowercase().as_str() {
            "user.name" => c.user_name = cut(v),
            "user.email" => c.user_email = cut(v),
            "user.signingkey" => c.signing_key = cut(v),
            "commit.gpgsign" => c.commit_gpgsign = truthy(v),
            "tag.gpgsign" => c.tag_gpgsign = truthy(v),
            "gpg.format" => c.gpg_format = cut(v),
            "gpg.ssh.allowedsignersfile" => c.allowed_signers_file = cut(v),
            _ => {}
        }
    }
    finish_signing_key(&mut c);
    c
}

/// Reduces an inline key to its fingerprint, a key path to home-relative
/// form, and fills `signing_key_fingerprint` for SSH keys it can read.
fn finish_signing_key(c: &mut pb::ReadinessGitConfig) {
    let k = c.signing_key.trim().to_string();
    if k.is_empty() {
        return;
    }
    if let Some(inline) = k
        .strip_prefix("key::")
        .or_else(|| k.starts_with("ssh-").then_some(k.as_str()))
    {
        c.signing_key_fingerprint = crate::keys::ssh_fingerprint(inline).unwrap_or_default();
        c.signing_key = format!("key::{}", c.signing_key_fingerprint);
        return;
    }
    if c.gpg_format == "ssh" || k.contains('/') || k.starts_with('~') {
        let p = crate::machine::expand(&k);
        let pubp = if p.extension().is_some_and(|e| e == "pub") {
            p.clone()
        } else {
            PathBuf::from(format!("{}.pub", p.display()))
        };
        if let Ok(text) = std::fs::read_to_string(&pubp) {
            c.signing_key_fingerprint =
                crate::keys::ssh_fingerprint(text.trim()).unwrap_or_default();
        }
        c.signing_key = crate::machine::home_rel(&p);
    }
}

pub fn parse_log(s: &str) -> Vec<pb::ReadinessCommit> {
    s.split('\x1e')
        .map(str::trim)
        .filter(|r| !r.is_empty())
        .filter_map(|r| {
            let f: Vec<&str> = r.split('\x1f').collect();
            Some(pb::ReadinessCommit {
                sha: f.first()?.to_string(),
                author_email: cut(f.get(1).copied().unwrap_or("")),
                committer_email: cut(f.get(2).copied().unwrap_or("")),
                signature: f.get(3).copied().unwrap_or("N").to_string(),
                signer_key: cut(f.get(4).copied().unwrap_or("")),
                at_ms: f.get(5).and_then(|t| t.parse::<i64>().ok()).unwrap_or(0) * 1000,
            })
        })
        .collect()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn remotes_lose_credentials_and_gain_a_forge() {
        let r = remote(
            "origin",
            "https://user:ghp_secret@github.com/Vulnesis/keleustes.git",
        );
        assert_eq!(r.url, "https://github.com/Vulnesis/keleustes.git");
        assert_eq!(
            (
                r.host.as_str(),
                r.owner.as_str(),
                r.repo.as_str(),
                r.forge.as_str()
            ),
            ("github.com", "Vulnesis", "keleustes", "github")
        );
        let r = remote("gl", "git@gitlab.com:group/sub/proj.git");
        assert_eq!(
            (
                r.host.as_str(),
                r.owner.as_str(),
                r.repo.as_str(),
                r.forge.as_str()
            ),
            ("gitlab.com", "group/sub", "proj", "gitlab")
        );
        let r = remote("cb", "ssh://git@codeberg.org:2222/me/thing");
        assert_eq!(r.url, "ssh://git@codeberg.org:2222/me/thing");
        assert_eq!(
            (r.host.as_str(), r.forge.as_str()),
            ("codeberg.org", "codeberg")
        );
        let r = remote("bb", "https://me@bitbucket.org/team/repo.git");
        assert_eq!(r.url, "https://bitbucket.org/team/repo.git");
        assert_eq!(r.forge, "bitbucket");
        let r = remote("local", "/srv/git/x.git");
        assert_eq!(
            (r.host.as_str(), r.forge.as_str(), r.repo.as_str()),
            ("", "", "x")
        );
    }

    #[test]
    fn parses_remote_v_once_per_name() {
        let s = "origin\thttps://github.com/a/b.git (fetch)\norigin\thttps://github.com/a/b.git (push)\nup\tgit@github.com:c/d.git (fetch)\n";
        let r = parse_remotes(s);
        assert_eq!(r.len(), 2);
        assert_eq!(r[1].owner, "c");
    }

    #[test]
    fn parses_branches_with_tracking() {
        let s = "main\x1fabc\x1forigin/main\x1fahead 2, behind 3\nfeat\x1fdef\x1f\x1f\ngone\x1f123\x1forigin/gone\x1fgone\n";
        let b = parse_branches(s);
        assert_eq!(b.len(), 3);
        assert_eq!((b[0].ahead, b[0].behind), (2, 3));
        assert_eq!(b[1].upstream, "");
        assert_eq!((b[2].ahead, b[2].behind), (0, 0));
    }

    #[test]
    fn parses_config_records() {
        let s = "user.name\nAda Lovelace\0user.email\nada@example.com\0commit.gpgsign\ntrue\0gpg.format\nssh\0";
        let c = config_from(s);
        assert_eq!(c.user_name, "Ada Lovelace");
        assert_eq!(c.user_email, "ada@example.com");
        assert!(c.commit_gpgsign);
        assert!(!c.tag_gpgsign);
        assert_eq!(c.gpg_format, "ssh");
    }

    #[test]
    fn inline_signing_keys_become_fingerprints() {
        let key =
            "ssh-ed25519 AAAAC3NzaC1lZDI1NTE5AAAAIGrn9mCYAmDgSrTqTr2F7ah6rMzGsbFCPMQ0KJUPEqZ7 me@x";
        let c = config_from(&format!("gpg.format\nssh\0user.signingkey\nkey::{key}\0"));
        assert!(c.signing_key_fingerprint.starts_with("SHA256:"), "{c:?}");
        assert_eq!(c.signing_key, format!("key::{}", c.signing_key_fingerprint));
        assert!(!c.signing_key.contains("AAAA"));
    }

    #[test]
    fn parses_log_records() {
        let s = "aaa\x1fa@x\x1fc@x\x1fG\x1fKEY1\x1f1700000000\x1e\nbbb\x1fb@x\x1fb@x\x1fN\x1f\x1f1700000100\x1e\n";
        let c = parse_log(s);
        assert_eq!(c.len(), 2);
        assert_eq!(c[0].signature, "G");
        assert_eq!(c[0].at_ms, 1_700_000_000_000);
        assert_eq!(c[1].signer_key, "");
    }
}
