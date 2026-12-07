use super::*;
use kls_core::library_fs::{
    FILES, FileStatus, apply_text, delete, files, load, reconcile, restore, sha, working,
};

const MINE: &str = "recommendations/mine.yaml";
const BROKEN: &str = "rules:\n  - id: Bad Id\n";

/// The rules in use are the process's: one test at a time.
static ONE: tokio::sync::Mutex<()> = tokio::sync::Mutex::const_new(());

fn lint(title: &str) -> String {
    format!(
        "rules:\n  - id: lint\n    title: {title}\n    event: pre-commit\n    choose:\n      - run: make lint\n"
    )
}

/// The title of the `lint` rule in use.
fn title() -> Option<String> {
    in_use()
        .iter()
        .find(|r| r.id == "lint")
        .map(|r| r.title.clone())
}

/// As when the process starts again.
async fn restart(core: &Core) {
    *IN_USE.write().unwrap() = InUse::new(Vec::new(), Vec::new());
    load(core).await.unwrap();
}

const CHECK: &str = "git-hooks/mine.sh";

/// The check the `guard` rule in use runs.
fn guard() -> Option<String> {
    in_use()
        .iter()
        .find(|r| r.id == "guard")
        .map(|r| r.body.clone())
}

fn guarded_by(check: &str) -> String {
    format!("rules:\n  - id: guard\n    title: G\n    event: pre-push\n    script: {check}\n")
}

#[tokio::test]
async fn a_rule_keeps_its_last_working_check() {
    let _one = ONE.lock().await;
    let dir = tempfile::tempdir().unwrap();
    let core = Core::open(dir.path(), None).await.unwrap();
    use_library(&core).await;
    let root = library_fs::root(&core).await;

    // A rule whose check does not exist is refused.
    let rule = guarded_by("mine");
    let e = apply_text(&core, MINE, &rule, None).await.unwrap_err();
    assert!(format!("{e:#}").contains(CHECK), "{e:#}");
    assert_eq!(guard(), None);

    // Both new in one pass.
    for (path, text) in [(MINE, rule.as_str()), (CHECK, "exit 1\n")] {
        let p = root.join(path);
        std::fs::create_dir_all(p.parent().unwrap()).unwrap();
        std::fs::write(p, text).unwrap();
    }
    let rep = reconcile(&core).await.unwrap();
    assert!(rep.refused.is_empty(), "{rep:?}");
    assert_eq!(guard().as_deref(), Some("exit 1\n"));

    // A broken edit stays on disk and out of use, after a restart too.
    std::fs::write(root.join(CHECK), "\n").unwrap();
    let rep = reconcile(&core).await.unwrap();
    assert_eq!(rep.refused.len(), 1, "{rep:?}");
    restart(&core).await;
    assert_eq!(guard().as_deref(), Some("exit 1\n"));
    #[cfg(unix)]
    assert!(
        apply_text(&core, CHECK, "if true; then\n", None)
            .await
            .is_err()
    );

    apply_text(&core, CHECK, "exit 2\n", None).await.unwrap();
    assert_eq!(guard().as_deref(), Some("exit 2\n"));
    restore(&core, CHECK, None).await.unwrap();
    assert_eq!(guard().as_deref(), Some("exit 1\n"));

    // An edit that names a check that is not there leaves the rule as it was.
    assert!(
        apply_text(&core, MINE, &guarded_by("gone"), None)
            .await
            .is_err()
    );
    assert_eq!(guard().as_deref(), Some("exit 1\n"));
}

#[tokio::test]
async fn the_last_working_version_stays_in_use() {
    let _one = ONE.lock().await;
    let dir = tempfile::tempdir().unwrap();
    let core = Core::open(dir.path(), None).await.unwrap();
    use_library(&core).await;
    let root = library_fs::root(&core).await;
    let on_disk = || std::fs::read_to_string(root.join(MINE)).unwrap();
    assert_eq!(title(), None);
    assert!(in_use().iter().any(|r| r.id == "sca-on-manifest"));

    // Good A.
    let a = lint("A");
    let rep = apply_text(&core, MINE, &a, Some("")).await.unwrap();
    assert_eq!(rep.read, [MINE], "{rep:?}");
    assert_eq!(title().as_deref(), Some("A"));
    assert_eq!(
        std::fs::read_to_string(root.join("builtin/recommendations/keleustes.yaml")).unwrap(),
        kls_builtin::dir(DIR).next().unwrap().1
    );

    // Broken B from the app: nothing changes, not even the file.
    assert!(
        apply_text(&core, MINE, BROKEN, Some(&sha(&a)))
            .await
            .is_err()
    );
    assert_eq!(on_disk(), a);

    // Broken B in an editor: the file keeps it, A stays in use.
    std::fs::write(root.join(MINE), BROKEN).unwrap();
    let rep = reconcile(&core).await.unwrap();
    assert_eq!(rep.refused.len(), 1, "{rep:?}");
    assert_eq!(on_disk(), BROKEN);
    assert_eq!(title().as_deref(), Some("A"));
    assert_eq!(working(&core, MINE).await.unwrap(), Some(a.clone()));
    restart(&core).await;
    reconcile(&core).await.unwrap();
    assert_eq!(title().as_deref(), Some("A"));
    assert_eq!(on_disk(), BROKEN);
    let (_, list) = files(&core).await.unwrap();
    let f = list.iter().find(|f| f.path == MINE).unwrap();
    assert!(matches!(f.status, FileStatus::Refused(_)) && f.restorable);

    // Restoring leaves the broken edit for the version in use.
    restore(&core, MINE, Some(&sha(BROKEN))).await.unwrap();
    assert_eq!(on_disk(), a);

    // Good C replaces A; Restore returns A.
    let c = lint("C");
    apply_text(&core, MINE, &c, Some(&sha(&a))).await.unwrap();
    assert_eq!(title().as_deref(), Some("C"));
    restore(&core, MINE, Some(&sha(&c))).await.unwrap();
    assert_eq!(title().as_deref(), Some("A"));
    assert_eq!(on_disk(), a);

    // A save over a text the caller has not seen is refused.
    assert!(apply_text(&core, MINE, &c, Some(&sha(&c))).await.is_err());
    assert!(apply_text(&core, MINE, &c, Some("")).await.is_err());
    assert_eq!(title().as_deref(), Some("A"));

    let rep = delete(&core, MINE, Some(&sha(&a))).await.unwrap();
    assert_eq!(rep.deleted, [MINE], "{rep:?}");
    assert_eq!(title(), None);
    reconcile(&core).await.unwrap();
    assert!(!root.join(MINE).exists());
}

#[tokio::test]
async fn files_from_before_are_taken_in_once() {
    let _one = ONE.lock().await;
    let dir = tempfile::tempdir().unwrap();
    let core = Core::open(dir.path(), None).await.unwrap();
    let d = library_fs::root(&core).await.join(DIR);
    std::fs::create_dir_all(&d).unwrap();
    std::fs::write(d.join("old.yml"), lint("Old")).unwrap();
    std::fs::write(d.join("bad.yaml"), BROKEN).unwrap();
    // In use before any pass.
    use_library(&core).await;
    assert_eq!(title().as_deref(), Some("Old"));
    let rep = reconcile(&core).await.unwrap();
    assert_eq!(rep.refused.len(), 1, "{rep:?}");
    assert!(d.join("old.yaml").exists() && !d.join("old.yml").exists());
    assert_eq!(std::fs::read_to_string(d.join("bad.yaml")).unwrap(), BROKEN);

    // From here on a start reads the accepted text, never the folder.
    std::fs::write(d.join("old.yaml"), lint("Unchecked")).unwrap();
    restart(&core).await;
    assert_eq!(title().as_deref(), Some("Old"));
    reconcile(&core).await.unwrap();
    assert_eq!(title().as_deref(), Some("Unchecked"));
}

#[tokio::test]
async fn a_broken_file_with_no_working_version_is_not_deleted() {
    let _one = ONE.lock().await;
    let dir = tempfile::tempdir().unwrap();
    let core = Core::open(dir.path(), None).await.unwrap();
    use_library(&core).await;
    let root = library_fs::root(&core).await;
    apply_text(&core, MINE, &lint("A"), None).await.unwrap();
    std::fs::write(root.join(MINE), BROKEN).unwrap();
    reconcile(&core).await.unwrap();
    // Deleted by another install on the database.
    core.store().remove_accepted(MINE).await.unwrap();
    for _ in 0..2 {
        reconcile(&core).await.unwrap();
        assert_eq!(std::fs::read_to_string(root.join(MINE)).unwrap(), BROKEN);
    }
}

#[tokio::test]
async fn rules_work_with_library_files_off() {
    let _one = ONE.lock().await;
    let dir = tempfile::tempdir().unwrap();
    let core = Core::open(dir.path(), None).await.unwrap();
    core.store().set_setting(FILES, "false").await.unwrap();
    use_library(&core).await;
    let (a, c) = (lint("A"), lint("C"));
    apply_text(&core, MINE, &a, Some("")).await.unwrap();
    assert_eq!(title().as_deref(), Some("A"));
    assert!(!library_fs::root(&core).await.join(MINE).exists());
    assert!(
        apply_text(&core, MINE, BROKEN, Some(&sha(&a)))
            .await
            .is_err()
    );
    apply_text(&core, MINE, &c, Some(&sha(&a))).await.unwrap();
    restart(&core).await;
    assert_eq!(title().as_deref(), Some("C"));
    assert_eq!(library_fs::read(&core, MINE).await.unwrap(), c);
    let (_, list) = files(&core).await.unwrap();
    assert!(list.iter().any(|f| f.path == MINE && f.restorable));
    restore(&core, MINE, None).await.unwrap();
    assert_eq!(title().as_deref(), Some("A"));
    delete(&core, MINE, Some(&sha(&a))).await.unwrap();
    assert_eq!(title(), None);
}

#[tokio::test]
async fn installs_sharing_a_database_share_the_rules() {
    let _one = ONE.lock().await;
    let dir = tempfile::tempdir().unwrap();
    let url = format!(
        "sqlite://{}?mode=rwc",
        dir.path().join("shared.db").display()
    );
    let a = Core::open(&dir.path().join("a"), Some(&url)).await.unwrap();
    let b = Core::open(&dir.path().join("b"), Some(&url)).await.unwrap();
    use_library(&a).await;
    use_library(&b).await;
    apply_text(&a, MINE, &lint("A"), None).await.unwrap();
    let rep = reconcile(&b).await.unwrap();
    assert!(rep.deleted.is_empty(), "{rep:?}");
    let rb = library_fs::root(&b).await;
    assert_eq!(std::fs::read_to_string(rb.join(MINE)).unwrap(), lint("A"));
    restart(&b).await;
    assert_eq!(title().as_deref(), Some("A"));
    // B's copy of the old text does not undo A's edit.
    apply_text(&a, MINE, &lint("C"), None).await.unwrap();
    reconcile(&b).await.unwrap();
    assert_eq!(std::fs::read_to_string(rb.join(MINE)).unwrap(), lint("C"));
    assert_eq!(title().as_deref(), Some("C"));
}
