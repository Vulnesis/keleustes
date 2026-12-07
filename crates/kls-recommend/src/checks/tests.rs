//! Each built-in check run by a real git, through the hook a rule installs.

use super::*;
use std::path::Path;
use std::process::{Command, Output};

struct Clone {
    dir: tempfile::TempDir,
}

impl Clone {
    /// A clone of an empty-but-for-one-commit remote, with `rule` installed.
    fn with(rule: &str) -> Self {
        let dir = tempfile::tempdir().unwrap();
        let c = Self { dir };
        let root = c.dir.path();
        c.ok(root, &["init", "-q", "--bare", "-b", "main", "remote.git"]);
        c.ok(root, &["clone", "-q", "remote.git", "work"]);
        let w = c.work();
        c.ok(&w, &["checkout", "-q", "-B", "main"]);
        c.ok(&w, &["config", "commit.gpgsign", "false"]);
        c.commit("a", "start");
        c.ok(&w, &["push", "-q", "-u", "origin", "main"]);
        c.ok(&w, &["remote", "set-head", "origin", "main"]);
        let r = crate::rules::merge(&[], &[])
            .0
            .into_iter()
            .find(|r| r.id == rule)
            .unwrap();
        let text = crate::script::generate(&r, &Default::default());
        assert!(kls_scan::hookfix::valid_script(&text), "{text}");
        let hook = w.join(".git/hooks").join(&r.event);
        std::fs::create_dir_all(hook.parent().unwrap()).unwrap();
        // Written by a child, so no other test's fork holds it open.
        let ok = Command::new("sh")
            .args(["-c", "printf %s \"$1\" > \"$2\" && chmod +x \"$2\"", "sh"])
            .arg(&text)
            .arg(&hook)
            .status()
            .unwrap();
        assert!(ok.success());
        c
    }

    fn work(&self) -> std::path::PathBuf {
        self.dir.path().join("work")
    }

    fn git(&self, at: &Path, args: &[&str]) -> Output {
        Command::new("git")
            .args(args)
            .current_dir(at)
            .env("HOME", self.dir.path())
            .env("GIT_CONFIG_NOSYSTEM", "1")
            .env("GIT_CONFIG_GLOBAL", "/dev/null")
            .env("PATH", "/usr/local/bin:/usr/bin:/bin")
            .envs([
                ("GIT_AUTHOR_NAME", "A"),
                ("GIT_AUTHOR_EMAIL", "a@example.com"),
                ("GIT_COMMITTER_NAME", "A"),
                ("GIT_COMMITTER_EMAIL", "a@example.com"),
            ])
            .output()
            .unwrap()
    }

    fn ok(&self, at: &Path, args: &[&str]) {
        let o = self.git(at, args);
        assert!(o.status.success(), "{args:?}: {}", err(&o));
    }

    fn commit(&self, file: &str, msg: &str) -> Output {
        let w = self.work();
        let p = w.join(file);
        std::fs::create_dir_all(p.parent().unwrap()).unwrap();
        std::fs::write(&p, msg).unwrap();
        self.ok(&w, &["add", "-f", file]);
        self.git(&w, &["commit", "-q", "-m", msg])
    }

    fn push(&self) -> Output {
        self.git(&self.work(), &["push", "-q", "origin", "HEAD"])
    }
}

fn err(o: &Output) -> String {
    String::from_utf8_lossy(&o.stderr).into_owned()
}

#[test]
fn a_fix_is_pushed_only_with_its_vex_document() {
    let c = Clone::with("vex-pre-push");
    let w = c.work();
    c.ok(&w, &["checkout", "-q", "-b", "fix"]);
    c.commit("b", "chore: nothing to do with security");
    assert!(c.push().status.success());

    c.commit("c", "fix: bump lib for CVE-2026-12345");
    let o = c.push();
    assert!(!o.status.success());
    assert!(err(&o).contains("CVE-2026-12345"), "{}", err(&o));

    c.commit(".vulnesis/vex/lib.openvex.json", "docs: vex");
    let o = c.push();
    assert!(o.status.success(), "{}", err(&o));

    // The document came with an earlier push of the same branch.
    c.commit("d", "fix(security): the other call");
    let o = c.push();
    assert!(o.status.success(), "{}", err(&o));

    // Deleting a branch sends nothing.
    c.ok(&w, &["push", "-q", "origin", "--delete", "fix"]);
}

#[test]
fn an_unsigned_commit_is_not_pushed() {
    let c = Clone::with("signed-pre-push");
    let w = c.work();
    c.commit("b", "unsigned one");
    let o = c.push();
    assert!(!o.status.success());
    assert!(err(&o).contains("unsigned one"), "{}", err(&o));
    assert!(!err(&o).contains("start"), "the remote has it already");

    let key = c.dir.path().join("key");
    let made = Command::new("ssh-keygen")
        .args(["-q", "-t", "ed25519", "-N", "", "-f"])
        .arg(&key)
        .status();
    if !made.is_ok_and(|s| s.success()) {
        return; // no ssh-keygen here
    }
    c.ok(&w, &["config", "gpg.format", "ssh"]);
    c.ok(&w, &["config", "user.signingkey", key.to_str().unwrap()]);
    c.ok(&w, &["commit", "-q", "--amend", "--no-edit", "-S"]);
    let o = c.push();
    assert!(o.status.success(), "{}", err(&o));
}

#[test]
fn a_commit_keeps_signing_on_and_the_trailer_policy() {
    let c = Clone::with("signed-commit-msg");
    let w = c.work();
    let o = c.commit("b", "one");
    assert!(err(&o).contains("commit signing is off"), "{}", err(&o));

    // On, but with this one commit unsigned so the test needs no key.
    let one = |msg: &str| {
        c.git(
            &w,
            &["commit", "-q", "--allow-empty", "--no-gpg-sign", "-m", msg],
        )
    };
    c.ok(&w, &["config", "commit.gpgsign", "true"]);
    let o = one("two");
    assert!(o.status.success(), "{}", err(&o));

    c.ok(&w, &["config", "--add", "keleustes.requireTrailer", "Refs"]);
    c.ok(
        &w,
        &[
            "config",
            "--add",
            "keleustes.refuseTrailer",
            "Co-authored-by",
        ],
    );
    let o = one("three");
    assert!(err(&o).contains("needs a refs trailer"), "{}", err(&o));
    let o = one("four\n\nRefs: #1\nCo-Authored-By: B <b@example.com>");
    assert!(
        err(&o).contains("may not have a co-authored-by"),
        "{}",
        err(&o)
    );
    let o = one("five\n\nRefs: #1");
    assert!(o.status.success(), "{}", err(&o));
}

#[test]
fn names_and_sizes_are_checked() {
    assert!(check("a-1", "exit 0").is_ok());
    assert!(check("../a", "exit 0").is_err());
    assert!(check("a", " \n").is_err());
    assert!(check("a", &"#".repeat(MAX + 1)).is_err());
}
