//! The `install_hook` readiness fix: puts a Keleustes-generated git hook
//! into one clone, next to whatever hooks it already runs, without
//! committing anything.
//!
//! - With no hook manager for the event, the event's hook becomes a small
//!   dispatcher that runs every executable in `<event>.d/` in order; an
//!   existing hook script moves to `<event>.d/00-original` first, so it
//!   keeps running.
//! - With lefthook, the script goes under the git directory and a command
//!   that runs it is added to `lefthook-local.yml` (which is then listed in
//!   `.git/info/exclude`, so it is not committed by accident).
//! - With pre-commit or husky owning the event, or `core.hooksPath`
//!   pointing outside the git directory (a hooks folder the repository
//!   tracks), a local install would change shared files: it is refused and
//!   the pull request remedy is the way.
//!
//! Only scripts Keleustes generated are accepted: they start with
//! `#!/bin/sh` and a `# keleustes:` header line.

use anyhow::{Context, Result, anyhow, bail};
use base64::Engine;
use serde_json::Value;
use std::path::{Path, PathBuf};
use std::time::Duration;

use crate::context::hooks::EVENTS;

const T: Duration = Duration::from_secs(15);
const MAX_SCRIPT: usize = 32 * 1024;
/// The first line of every dispatcher this writes.
pub const DISPATCHER_MARK: &str = "# keleustes: hook dispatcher";
/// Hooks git feeds on standard input.
const STDIN_EVENTS: &[&str] = &[
    "pre-push",
    "post-rewrite",
    "reference-transaction",
    "push-to-checkout",
];

/// Whether `s` is a name this fix accepts ("keleustes-pre-commit-sca").
pub fn valid_name(s: &str) -> bool {
    s.strip_prefix("keleustes-").is_some_and(|rest| {
        !rest.is_empty()
            && rest.len() <= 60
            && rest
                .chars()
                .all(|c| c.is_ascii_lowercase() || c.is_ascii_digit() || c == '-')
    })
}

/// Whether `script` looks like one Keleustes generated.
pub fn valid_script(script: &str) -> bool {
    let mut lines = script.lines();
    script.len() <= MAX_SCRIPT
        && lines.next() == Some("#!/bin/sh")
        && lines.next().is_some_and(|l| l.starts_with("# keleustes:"))
        && !script.contains('\0')
}

/// The dispatcher for `event`.
pub fn dispatcher(event: &str) -> String {
    let run = if STDIN_EVENTS.contains(&event) {
        "  \"$hook\" \"$@\" < \"$input\" || { status=$?; rm -f \"$input\"; exit $status; }"
    } else {
        "  \"$hook\" \"$@\" || exit $?"
    };
    let (setup, cleanup) = if STDIN_EVENTS.contains(&event) {
        (
            "input=\"$(mktemp)\"\ncat > \"$input\"\n",
            "rm -f \"$input\"\n",
        )
    } else {
        ("", "")
    };
    format!(
        "#!/bin/sh\n{DISPATCHER_MARK}\n# Runs every executable in {event}.d, in order; the first failure stops the {event}.\n\
         dir=\"$(dirname \"$0\")/{event}.d\"\n[ -d \"$dir\" ] || exit 0\n{setup}\
         for hook in \"$dir\"/*; do\n  [ -f \"$hook\" ] && [ -x \"$hook\" ] || continue\n{run}\ndone\n{cleanup}exit 0\n"
    )
}

/// Runs the fix with checked `install_hook` arguments.
pub async fn install(a: &Value) -> Result<String> {
    let repo_arg = a["repo"]
        .as_str()
        .ok_or_else(|| anyhow!("fix argument repo missing"))?;
    let repo = crate::machine::expand(repo_arg);
    let event = a["event"].as_str().unwrap_or("");
    if !EVENTS.contains(&event) {
        bail!("{event:?} is not a git hook event");
    }
    let name = a["name"].as_str().unwrap_or("");
    if !valid_name(name) {
        bail!("{name:?} is not a Keleustes hook name");
    }
    let script = base64::engine::general_purpose::STANDARD
        .decode(a["script"].as_str().unwrap_or(""))
        .ok()
        .and_then(|b| String::from_utf8(b).ok())
        .filter(|s| valid_script(s))
        .ok_or_else(|| anyhow!("the hook script is not one Keleustes generated"))?;
    if !crate::walk::is_repo(&repo) {
        bail!("{repo_arg} is not a git repository");
    }
    let git = crate::git::program().ok_or_else(|| anyhow!("git is not installed"))?;
    let path_of = |args: &'static [&'static str]| {
        let git = git.clone();
        let repo = repo.clone();
        async move {
            crate::exec::run(&git, args, Some(&repo), T)
                .await
                .filter(|o| o.ok)
                .map(|o| abs(&repo, o.stdout.trim()))
                .ok_or_else(|| anyhow!("git rev-parse {} failed", args.join(" ")))
        }
    };
    let hooks_dir = path_of(&["rev-parse", "--git-path", "hooks"]).await?;
    let git_dir = path_of(&["rev-parse", "--git-common-dir"]).await?;
    let ctx = crate::context::hooks::read(&repo, Some(&hooks_dir), "");
    let owner = ctx
        .hooks
        .iter()
        .find(|h| h.event == event && h.source != "git")
        .map(|h| h.source.clone());

    if ctx.managers.iter().any(|m| m == "lefthook") {
        return install_lefthook(&repo, &git_dir, event, name, &script);
    }
    if let Some(m) = owner {
        bail!(
            "{m} runs this repository's {event} hook; propose the hook in a pull request instead"
        );
    }
    if !canon(&hooks_dir).starts_with(canon(&git_dir)) {
        bail!(
            "core.hooksPath points at {}, outside the git directory; propose the hook in a pull request instead",
            hooks_dir.display()
        );
    }
    install_dispatched(&hooks_dir, event, name, &script)
}

fn abs(repo: &Path, p: &str) -> PathBuf {
    let p = PathBuf::from(p);
    if p.is_absolute() { p } else { repo.join(p) }
}

fn canon(p: &Path) -> PathBuf {
    std::fs::canonicalize(p).unwrap_or_else(|_| p.to_path_buf())
}

fn write_exec(p: &Path, body: &str) -> Result<()> {
    if let Some(d) = p.parent() {
        std::fs::create_dir_all(d)?;
    }
    std::fs::write(p, body).with_context(|| format!("writing {}", p.display()))?;
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        std::fs::set_permissions(p, std::fs::Permissions::from_mode(0o755))?;
    }
    Ok(())
}

fn install_dispatched(hooks: &Path, event: &str, name: &str, script: &str) -> Result<String> {
    let hook = hooks.join(event);
    let dir = hooks.join(format!("{event}.d"));
    std::fs::create_dir_all(&dir)?;
    let mut notes = Vec::new();
    let ours = std::fs::read_to_string(&hook).is_ok_and(|t| t.contains(DISPATCHER_MARK));
    if hook.exists() && !ours {
        let keep = dir.join("00-original");
        if keep.exists() {
            bail!(
                "{} already exists; move it before installing",
                keep.display()
            );
        }
        std::fs::rename(&hook, &keep)?;
        notes.push(format!(
            "moved the existing {event} hook to {}",
            keep.display()
        ));
    }
    if !ours {
        write_exec(&hook, &dispatcher(event))?;
        notes.push(format!(
            "installed the {event} dispatcher at {}",
            hook.display()
        ));
    }
    let target = dir.join(format!("50-{name}"));
    write_exec(&target, script)?;
    notes.push(format!("installed {}", target.display()));
    Ok(notes.join("\n"))
}

/// The hook's own arguments as lefthook passes them on.
pub fn lefthook_args(event: &str) -> &'static str {
    match event {
        "commit-msg" | "prepare-commit-msg" => " {1}",
        "pre-push" => " {1} {2}",
        "post-checkout" => " {1} {2} {3}",
        _ => "",
    }
}

fn install_lefthook(
    repo: &Path,
    git_dir: &Path,
    event: &str,
    name: &str,
    script: &str,
) -> Result<String> {
    use serde_norway::{Mapping, Value as Y};
    let target = git_dir
        .join("keleustes")
        .join("hooks")
        .join(format!("{name}.sh"));
    write_exec(&target, script)?;
    let local = repo.join("lefthook-local.yml");
    let mut doc: Y = match std::fs::read_to_string(&local) {
        Ok(t) if !t.trim().is_empty() => {
            serde_norway::from_str(&t).with_context(|| format!("reading {}", local.display()))?
        }
        _ => Y::Mapping(Mapping::new()),
    };
    let root = doc
        .as_mapping_mut()
        .ok_or_else(|| anyhow!("{} is not a mapping", local.display()))?;
    let ev = root
        .entry(Y::String(event.into()))
        .or_insert_with(|| Y::Mapping(Mapping::new()));
    let ev = ev
        .as_mapping_mut()
        .ok_or_else(|| anyhow!("{event} in lefthook-local.yml is not a mapping"))?;
    let cmds = ev
        .entry(Y::String("commands".into()))
        .or_insert_with(|| Y::Mapping(Mapping::new()));
    let cmds = cmds
        .as_mapping_mut()
        .ok_or_else(|| anyhow!("{event}.commands in lefthook-local.yml is not a mapping"))?;
    let mut cmd = Mapping::new();
    cmd.insert(
        Y::String("run".into()),
        Y::String(format!(
            "sh {}{}",
            shell_quote(&target.to_string_lossy()),
            lefthook_args(event)
        )),
    );
    cmds.insert(Y::String(name.into()), Y::Mapping(cmd));
    std::fs::write(&local, serde_norway::to_string(&doc)?)?;
    // Keep the local override out of commits.
    let exclude = git_dir.join("info").join("exclude");
    let listed = std::fs::read_to_string(&exclude)
        .unwrap_or_default()
        .lines()
        .any(|l| l.trim() == "lefthook-local.yml" || l.trim() == "/lefthook-local.yml");
    if !listed {
        if let Some(d) = exclude.parent() {
            std::fs::create_dir_all(d)?;
        }
        let mut t = std::fs::read_to_string(&exclude).unwrap_or_default();
        if !t.is_empty() && !t.ends_with('\n') {
            t.push('\n');
        }
        t.push_str("/lefthook-local.yml\n");
        std::fs::write(&exclude, t)?;
    }
    Ok(format!(
        "installed {}\nadded {name} to {event} in {} (run `lefthook install` if lefthook's hooks are not installed yet)",
        target.display(),
        local.display()
    ))
}

fn shell_quote(s: &str) -> String {
    if s.chars()
        .all(|c| c.is_ascii_alphanumeric() || "/._-~".contains(c))
    {
        s.to_string()
    } else {
        format!("'{}'", s.replace('\'', r"'\''"))
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    const SCRIPT: &str = "#!/bin/sh\n# keleustes: recommend hook.pre-commit.sca\necho sca\n";

    fn b64(s: &str) -> String {
        base64::engine::general_purpose::STANDARD.encode(s)
    }

    async fn git_repo() -> tempfile::TempDir {
        let d = tempfile::tempdir().unwrap();
        let git = crate::git::program().expect("git");
        crate::exec::run(&git, &["init", "-q"], Some(d.path()), T)
            .await
            .unwrap();
        d
    }

    #[test]
    fn names_and_scripts_are_checked() {
        assert!(valid_name("keleustes-pre-commit-sca"));
        assert!(!valid_name("pre-commit"));
        assert!(!valid_name("keleustes-../x"));
        assert!(valid_script(SCRIPT));
        assert!(!valid_script("#!/bin/sh\nrm -rf /\n"));
        assert!(dispatcher("pre-push").contains("< \"$input\""));
        assert!(!dispatcher("pre-commit").contains("$input"));
    }

    #[tokio::test]
    async fn chains_an_existing_hook_behind_a_dispatcher() {
        let d = git_repo().await;
        let hooks = d.path().join(".git/hooks");
        write_exec(&hooks.join("pre-commit"), "#!/bin/sh\necho mine\n").unwrap();
        let args = json!({
            "repo": d.path().to_string_lossy(), "event": "pre-commit",
            "name": "keleustes-pre-commit-sca", "script": b64(SCRIPT),
        });
        install(&args).await.unwrap();
        let hook = std::fs::read_to_string(hooks.join("pre-commit")).unwrap();
        assert!(hook.contains(DISPATCHER_MARK));
        assert_eq!(
            std::fs::read_to_string(hooks.join("pre-commit.d/00-original")).unwrap(),
            "#!/bin/sh\necho mine\n"
        );
        assert_eq!(
            std::fs::read_to_string(hooks.join("pre-commit.d/50-keleustes-pre-commit-sca"))
                .unwrap(),
            SCRIPT
        );
        // Installing again changes nothing else.
        install(&args).await.unwrap();
        assert_eq!(
            std::fs::read_dir(hooks.join("pre-commit.d"))
                .unwrap()
                .count(),
            2
        );
        // The next scan sees the Keleustes hook behind the dispatcher.
        let seen = crate::context::hooks::read(d.path(), Some(&hooks), "");
        let pc = seen.hooks.iter().find(|h| h.event == "pre-commit").unwrap();
        assert!(
            pc.tokens.contains(&"keleustes-pre-commit-sca".to_string()),
            "{:?}",
            pc.tokens
        );

        // The dispatcher runs both, original first; a failure stops the commit.
        #[cfg(unix)]
        {
            let out = std::process::Command::new(hooks.join("pre-commit"))
                .current_dir(d.path())
                .output()
                .unwrap();
            assert!(out.status.success());
            assert_eq!(String::from_utf8_lossy(&out.stdout), "mine\nsca\n");
            write_exec(
                &hooks.join("pre-commit.d/00-original"),
                "#!/bin/sh\nexit 3\n",
            )
            .unwrap();
            let out = std::process::Command::new(hooks.join("pre-commit"))
                .current_dir(d.path())
                .output()
                .unwrap();
            assert_eq!(out.status.code(), Some(3));
        }
    }

    #[tokio::test]
    async fn lefthook_gets_a_local_command() {
        let d = git_repo().await;
        std::fs::write(
            d.path().join("lefthook.yml"),
            "pre-commit:\n  commands:\n    lint:\n      run: eslint\n",
        )
        .unwrap();
        let args = json!({
            "repo": d.path().to_string_lossy(), "event": "pre-commit",
            "name": "keleustes-pre-commit-sca", "script": b64(SCRIPT),
        });
        install(&args).await.unwrap();
        let local = std::fs::read_to_string(d.path().join("lefthook-local.yml")).unwrap();
        assert!(local.contains("keleustes-pre-commit-sca"), "{local}");
        assert!(
            local.contains("keleustes/hooks/keleustes-pre-commit-sca.sh"),
            "{local}"
        );
        let exclude = std::fs::read_to_string(d.path().join(".git/info/exclude")).unwrap();
        assert!(exclude.contains("/lefthook-local.yml"));
        assert_eq!(
            std::fs::read_to_string(d.path().join("lefthook.yml")).unwrap(),
            "pre-commit:\n  commands:\n    lint:\n      run: eslint\n",
            "the shared config is untouched"
        );
        let seen = crate::context::hooks::read(d.path(), None, "");
        let pc = seen.hooks.iter().find(|h| h.event == "pre-commit").unwrap();
        assert!(pc.tokens.contains(&"eslint".to_string()), "{:?}", pc.tokens);
        assert!(
            pc.tokens.contains(&"keleustes-pre-commit-sca".to_string()),
            "{:?}",
            pc.tokens
        );
    }

    #[tokio::test]
    async fn refuses_shared_hooks() {
        let d = git_repo().await;
        std::fs::write(d.path().join(".pre-commit-config.yaml"), "repos: []\n").unwrap();
        write_exec(
            &d.path().join(".git/hooks/pre-commit"),
            "#!/bin/sh\n# File generated by pre-commit: https://pre-commit.com\n",
        )
        .unwrap();
        let args = json!({
            "repo": d.path().to_string_lossy(), "event": "pre-commit",
            "name": "keleustes-pre-commit-sca", "script": b64(SCRIPT),
        });
        let e = install(&args).await.unwrap_err().to_string();
        assert!(e.contains("pull request"), "{e}");
        let bad = json!({
            "repo": d.path().to_string_lossy(), "event": "pre-commit",
            "name": "keleustes-x", "script": b64("#!/bin/sh\nrm -rf ~\n"),
        });
        assert!(install(&bad).await.is_err());
    }
}
