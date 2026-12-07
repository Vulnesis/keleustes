//! Every file in the repository's `library/` passes the checks its kind has,
//! as it would in a person's own library.

use kls_core::{Core, library_fs};

#[tokio::test]
async fn every_shipped_file_passes_its_checks() {
    let dir = tempfile::tempdir().unwrap();
    let core = Core::open(dir.path(), None).await.unwrap();
    kls_engine::library_files::register();
    kls_recommend::library::use_library(&core).await;
    let mut bad = Vec::new();
    for (path, text) in kls_builtin::FILES {
        let checked = match library_fs::writable(path) {
            Ok(()) => library_fs::check(&core, path, text).await,
            e => e,
        };
        if let Err(e) = checked {
            bad.push(format!("library/{path}: {e:#}"));
        }
    }
    assert!(bad.is_empty(), "{}", bad.join("\n"));

    // And each has its read-only copy.
    library_fs::reconcile(&core).await.unwrap();
    let root = library_fs::root(&core).await;
    for (path, text) in kls_builtin::FILES {
        let copy = root.join(library_fs::BUILTIN_DIR).join(path);
        assert_eq!(std::fs::read_to_string(copy).unwrap(), *text, "{path}");
    }
}
