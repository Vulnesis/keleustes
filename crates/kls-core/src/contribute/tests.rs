use std::sync::Mutex;

use super::*;

/// A forge that keeps what it was asked to open.
#[derive(Default)]
pub(crate) struct FakeForge {
    pub opened: Mutex<Vec<PullRequest>>,
    /// The one file every repository holds.
    pub file: Mutex<Option<String>>,
}

#[async_trait::async_trait]
impl PullRequests for FakeForge {
    async fn route(&self, _repo: &str) -> Result<Route> {
        Ok(Route {
            login: "ana".into(),
            can_push: false,
            public: true,
        })
    }
    async fn file(&self, _repo: &str, _path: &str) -> Result<Option<String>> {
        Ok(self.file.lock().unwrap().clone())
    }
    async fn open(&self, pr: &PullRequest) -> Result<String> {
        self.opened.lock().unwrap().push(pr.clone());
        Ok("https://example.com/pull/1".into())
    }
}

async fn setup() -> (Core, Arc<FakeForge>, tempfile::TempDir) {
    let dir = tempfile::tempdir().unwrap();
    let core = Core::open(dir.path(), None).await.unwrap();
    let forge = Arc::new(FakeForge::default());
    core.set_pull_requests(forge.clone());
    (core, forge, dir)
}

const PATH: &str = "prompt/triage.md";

async fn save(core: &Core, body: &str) {
    crate::vault::save_library(core, "", "prompt", "triage", "Triage", body, "")
        .await
        .unwrap();
    lf::reconcile(core).await.unwrap();
}

async fn propose(core: &Core, path: &str) -> Result<Draft> {
    draft(
        core,
        &[path.to_string()],
        "add a triage prompt",
        "It helps.",
    )
    .await
}

#[tokio::test]
async fn a_file_is_shown_whole_and_opened_as_reviewed() {
    let (core, forge, _d) = setup().await;
    save(&core, "Sort the issues.\n").await;
    let d = propose(&core, PATH).await.unwrap();
    let shown = d.preview();
    for want in [
        "PUBLIC",
        "Vulnesis/keleustes",
        "Opens: issue as ana",
        "in your fork",
        "shows that account's email address, unless",
        "feat(library): add a triage prompt",
        "library/prompt/triage.md",
        "Sort the issues.",
    ] {
        assert!(shown.contains(want), "{want}: {shown}");
    }
    assert!(d.warnings.is_empty(), "{:?}", d.warnings);
    d.open(&core, "owner").await.unwrap();
    assert_eq!(
        forge.opened.lock().unwrap().as_slice(),
        std::slice::from_ref(&d.pr)
    );

    save(&core, "Something else.\n").await;
    let e = d.open(&core, "owner").await.unwrap_err();
    assert!(e.to_string().contains("changed since"), "{e}");
    assert_eq!(forge.opened.lock().unwrap().len(), 1);
}

#[tokio::test]
async fn private_content_is_stopped_or_pointed_out() {
    let (core, _forge, _d) = setup().await;
    let store = core.store();
    store
        .insert_node("n1", "Build-01", &Default::default(), "s", "t")
        .await
        .unwrap();
    for (name, visibility) in [("vault-x", "private"), ("site", "public")] {
        store
            .gh_upsert_repo(&kls_store::github::GhRepo {
                full_name: format!("acme/{name}"),
                owner: "acme".into(),
                name: name.into(),
                visibility: visibility.into(),
                ..Default::default()
            })
            .await
            .unwrap();
    }
    for (body, why) in [
        (format!("ghp_{}", "a1".repeat(18)), "secret"),
        ("Look in /home/ana/src".into(), "home folder"),
        (r"Look in C:\Users\ana\src".into(), "home folder"),
        ("Clone acme/vault-x first".into(), "private repository"),
        ("Hid\u{200b}den".into(), "do not show"),
    ] {
        save(&core, &body).await;
        let e = propose(&core, PATH).await.unwrap_err().to_string();
        assert!(e.contains(why), "{body}: {e}");
    }
    save(
        &core,
        "Run on build-01 for vault-x, ask ana@example.com. See acme/site, rebuild-01x.",
    )
    .await;
    let w = propose(&core, PATH).await.unwrap().warnings;
    assert_eq!(w.len(), 3, "{w:?}");
    save(&core, "Use actions/checkout@v4.1 and npx @acme/tool@1.2.3").await;
    let w = propose(&core, PATH).await.unwrap().warnings;
    assert!(w.is_empty(), "{w:?}");
}

#[tokio::test]
async fn only_what_keleustes_ships_can_be_proposed() {
    let (core, _forge, _d) = setup().await;
    let server = r#"{"name":"gh","transport":"stdio","command":"gh-mcp","env":{"REGION":"eu"}}"#;
    crate::vault::save_library(&core, "", "mcp", "gh", "", server, "")
        .await
        .unwrap();
    lf::reconcile(&core).await.unwrap();
    for (path, why) in [
        ("models.yaml", "not a kind"),
        ("budget/all.md", "not a kind"),
        ("builtin/agents/x.md", "read-only"),
        ("../x.md", "not a path"),
        ("prompt/none.md", "has no"),
        ("mcp/gh.md", "your own value for REGION"),
    ] {
        let e = propose(&core, path).await.unwrap_err().to_string();
        assert!(e.contains(why), "{path}: {e}");
    }
    save(&core, "x\n").await;
    let long = "x".repeat(80);
    assert!(draft(&core, &[PATH.into()], &long, "y").await.is_err());
    assert!(draft(&core, &[PATH.into()], "x", " ").await.is_err());
}
