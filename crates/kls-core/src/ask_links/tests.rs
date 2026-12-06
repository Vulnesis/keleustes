use super::*;
use crate::belai::ExtrasUpdate;
use kls_store::belai::AskOption;
use kls_store::sessions::Session;

async fn core() -> (Core, tempfile::TempDir) {
    let dir = tempfile::tempdir().unwrap();
    (Core::open(dir.path(), None).await.unwrap(), dir)
}

fn ask(forge_url: &str) -> PendingAsk {
    PendingAsk {
        id: "a1".into(),
        kind: "permission".into(),
        title: "permission: Bash rm".into(),
        options: vec![
            AskOption {
                id: "allow_once".into(),
                label: "Allow once".into(),
            },
            AskOption {
                id: "deny".into(),
                label: "Deny".into(),
            },
        ],
        forge_url: forge_url.into(),
        ..Default::default()
    }
}

/// A session in `repo` waiting on [`ask`], reported by host `n1`.
async fn waiting(c: &Core, repo: &str, forge_url: &str) {
    c.session_upsert(
        "n1",
        Session {
            id: "s1".into(),
            state: "waiting".into(),
            repo: repo.into(),
            pending_question_id: "a1".into(),
            pending_question: "permission: Bash rm".into(),
            ..Default::default()
        },
    )
    .await
    .unwrap();
    c.session_extras_apply(
        "n1",
        "s1",
        ExtrasUpdate {
            pending_ask: Some(ask(forge_url)),
            ..Default::default()
        },
    )
    .await
    .unwrap();
}

fn comment(author: &str, association: &str, body: &str) -> Value {
    json!({ "repo": "Acme/API", "number": 7, "body": body, "author": author,
            "authorAssociation": association, "url": "https://github.com/acme/api/issues/7#c1" })
}

async fn answers(c: &Core) -> Vec<Value> {
    c.store()
        .inbox_items("s1", 50)
        .await
        .unwrap()
        .into_iter()
        .filter(|i| i.kind == "answer")
        .map(|i| serde_json::from_str(&i.payload_json).unwrap())
        .collect()
}

#[test]
fn urls_and_repositories_are_read_the_same_way() {
    assert_eq!(
        parse_url("https://github.com/Acme/API/issues/7#issuecomment-1").unwrap(),
        ("github.com".into(), "acme/api".into(), 7)
    );
    assert_eq!(parse_url("https://ghe.corp/a/b/pull/12/").unwrap().2, 12);
    for bad in [
        "http://github.com/a/b/issues/1",
        "https://github.com/a/b",
        "https://github.com/a/b/issues/x",
        "https://github.com/a/b/issues/0",
        "https://github.com/a/b/commit/abc",
    ] {
        assert!(parse_url(bad).is_err(), "{bad}");
    }
    for (repo, key) in [
        ("acme/api", "acme/api"),
        ("github.com/Acme/API", "acme/api"),
        ("https://github.com/acme/api.git", "acme/api"),
        ("git@github.com:acme/api.git", "acme/api"),
    ] {
        assert_eq!(repo_key(repo).as_deref(), Some(key), "{repo}");
    }
    assert_eq!(repo_key(""), None);
}

#[tokio::test]
async fn a_host_link_in_the_sessions_repository_reaches_the_checkpoint() {
    let (c, _d) = core().await;
    waiting(
        &c,
        "github.com/acme/api",
        "https://github.com/acme/api/issues/7",
    )
    .await;
    let l = current(&c, "s1").await.unwrap().unwrap();
    assert_eq!(
        (l.repo.as_str(), l.number, l.source.as_str()),
        ("acme/api", 7, "host")
    );
    let cp = c
        .needs_you()
        .await
        .unwrap()
        .into_iter()
        .find(|x| x.session_id.as_deref() == Some("s1"))
        .unwrap();
    assert_eq!(cp.url, "https://github.com/acme/api/issues/7");
}

#[tokio::test]
async fn a_link_outside_the_repository_or_to_another_question_is_refused() {
    let (c, _d) = core().await;
    waiting(&c, "acme/api", "https://github.com/evil/repo/issues/1").await;
    assert!(current(&c, "s1").await.unwrap().is_none());
    assert!(
        link(
            &c,
            "s1",
            "other",
            "https://github.com/acme/api/issues/7",
            "cli"
        )
        .await
        .is_err()
    );
    assert!(
        link_ask(&c, "nope", "https://github.com/acme/api/issues/7", "cli")
            .await
            .is_err()
    );
    let l = link_ask(&c, "a1", "https://github.com/acme/api/pull/9", "cli")
        .await
        .unwrap();
    assert_eq!((l.number, l.source.as_str()), (9, "cli"));
}

#[tokio::test]
async fn a_members_comment_answers_once_and_others_are_ignored() {
    let (c, _d) = core().await;
    waiting(&c, "acme/api", "https://github.com/acme/api/issues/7").await;

    assert_eq!(
        on_comment(&c, &comment("drive-by", "NONE", "Allow once"))
            .await
            .unwrap(),
        0
    );
    let mut cmd = comment("ana", "MEMBER", "/sf fix");
    cmd["command"] = json!("fix");
    assert_eq!(on_comment(&c, &cmd).await.unwrap(), 0);
    let mut own = comment("keleustes-bot", "MEMBER", "Allow once");
    own["fromFactory"] = json!(true);
    assert_eq!(on_comment(&c, &own).await.unwrap(), 0);
    assert!(answers(&c).await.is_empty());

    assert_eq!(
        on_comment(&c, &comment("ana", "MEMBER", "deny\nToo risky on main."))
            .await
            .unwrap(),
        1
    );
    let got = answers(&c).await;
    assert_eq!(got.len(), 1);
    assert_eq!(got[0]["questionId"], "a1");
    assert_eq!(got[0]["decision"], "deny");
    assert!(
        got[0]["text"]
            .as_str()
            .unwrap()
            .contains("Too risky on main.")
    );

    // Answered: a second comment does nothing.
    assert_eq!(
        on_comment(&c, &comment("bo", "OWNER", "Allow once"))
            .await
            .unwrap(),
        0
    );
    assert_eq!(answers(&c).await.len(), 1);
}

#[test]
fn free_text_is_the_answers_text() {
    let a = ask("");
    match answer_of(&a, "ana", "u", "Use the staging database instead.") {
        InboxBody::Answer { decision, text, .. } => {
            assert!(decision.is_empty());
            assert!(text.contains("ana answered on u"));
        }
        other => panic!("{other:?}"),
    }
}
