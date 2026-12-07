use super::*;
use kls_core::library_fs::{FileStatus, files, reconcile, save};

#[tokio::test]
async fn rule_files_are_checked_kept_and_shown_with_a_builtin_copy() {
    let dir = tempfile::tempdir().unwrap();
    let core = Core::open(dir.path(), None).await.unwrap();
    use_library(&core).await;
    let root = library_fs::root(&core).await;
    assert_eq!(super::dir(), Some(root.join(DIR)));

    // A file already in the folder is read in on the first pass.
    std::fs::create_dir_all(root.join(DIR)).unwrap();
    std::fs::write(root.join("recommendations/mine.yaml"), "rules: []\n").unwrap();
    let rep = reconcile(&core).await.unwrap();
    assert!(
        rep.read.contains(&"recommendations/mine.yaml".to_string()),
        "{rep:?}"
    );
    assert_eq!(
        std::fs::read_to_string(root.join("builtin/recommendations.yaml")).unwrap(),
        rules::BUILTIN
    );

    for (n, t) in checks::BUILTIN {
        assert_eq!(
            std::fs::read_to_string(root.join(format!("builtin/git-hooks/{n}.sh"))).unwrap(),
            *t
        );
    }

    // A check that does not parse is refused, one that does is kept.
    let rep = save(&core, "git-hooks/mine.sh", "exit 1\n").await.unwrap();
    assert!(rep.refused.is_empty(), "{rep:?}");
    #[cfg(unix)]
    {
        let rep = save(&core, "git-hooks/mine.sh", "if true; then\n")
            .await
            .unwrap();
        assert_eq!(rep.refused.len(), 1, "{rep:?}");
        kls_core::library_fs::delete(&core, "git-hooks/mine.sh")
            .await
            .unwrap();
    }

    // A broken edit is refused and left on disk; the reason is shown.
    let rep = save(
        &core,
        "recommendations/mine.yaml",
        "rules:\n  - id: Bad Id\n",
    )
    .await
    .unwrap();
    assert_eq!(rep.refused.len(), 1, "{rep:?}");
    assert_eq!(
        std::fs::read_to_string(root.join("recommendations/mine.yaml")).unwrap(),
        "rules:\n  - id: Bad Id\n"
    );
    let (_, list) = files(&core).await.unwrap();
    let state = |p: &str| list.iter().find(|f| f.path == p).map(|f| f.status.clone());
    assert!(matches!(
        state("recommendations/mine.yaml"),
        Some(FileStatus::Refused(_))
    ));
    assert_eq!(
        state("builtin/recommendations.yaml"),
        Some(FileStatus::ReadOnly)
    );

    // A deleted rule file is simply gone.
    let rep = kls_core::library_fs::delete(&core, "recommendations/mine.yaml")
        .await
        .unwrap();
    assert!(rep.refused.is_empty(), "{rep:?}");
    assert!(!root.join("recommendations/mine.yaml").exists());
    let rep = reconcile(&core).await.unwrap();
    assert!(!root.join("recommendations/mine.yaml").exists(), "{rep:?}");
}
