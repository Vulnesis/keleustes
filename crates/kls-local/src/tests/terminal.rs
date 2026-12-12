//! Sessions in a window, against a stand-in that draws and reads keys.

use super::*;

fn tui() -> Found {
    let mut f = found();
    let script = Path::new(env!("CARGO_MANIFEST_DIR")).join("tests/fixtures/fake-tui.sh");
    f.pre = vec![script.display().to_string()];
    f.launch = launch::by_id("claude-code");
    f.info.runs = vec![JSON.into(), TERMINAL.into()];
    f.info.allow_keys = f.launch.unwrap().keys.allow.clone();
    f
}

async fn rig() -> Rig {
    let mut r = Rig::with(vec![tui()], None).await;
    r.run = TERMINAL.into();
    r
}

async fn asks(r: &Rig, s: &Session) -> (String, String) {
    until("a question", async || {
        let s = r.core.store().session(&s.id).await.unwrap().unwrap();
        (s.state == "waiting").then_some((s.pending_question_id, s.pending_question))
    })
    .await
}

async fn answer(r: &Rig, s: &Session, say: &str) {
    let (id, _) = asks(r, s).await;
    let sent = r.core.queue_ask_answer(&s.id, &id, say, "", "owner");
    sent.await.unwrap();
}

async fn says(r: &Rig, s: &Session, what: &str) {
    until(what, async || {
        r.texts(s).await.iter().any(|t| t == what).then_some(())
    })
    .await
}

#[tokio::test(flavor = "multi_thread")]
async fn it_runs_in_a_window_with_a_screen() {
    let r = rig().await;
    let s = r.start("say hello", "idle").await;
    says(&r, &s, "assistant: hello").await;
    assert_eq!(r.texts(&s).await, ["user: say hello", "assistant: hello"]);
    assert!(r.hub.screen_live(&s.id));
    let rt = tokio::runtime::Handle::current();
    let shown = r.hub.screen(&rt, &s.id).unwrap();
    assert!(String::from_utf8_lossy(&shown.replay).contains("ready"));
    r.core
        .queue_prompt_from(&s.id, "again", "owner")
        .await
        .unwrap();
    until("a second answer, in the same window", async || {
        (r.texts(&s).await.len() == 4).then_some(())
    })
    .await;
    let args = std::fs::read_to_string(r.work.join("repo/args.log")).unwrap();
    assert_eq!(args.lines().count(), 1, "{args}");
    let env = std::fs::read_to_string(r.work.join("repo/env.log")).unwrap();
    assert!(!env.contains("CARGO_"), "only the named variables go in");
    let s = r.session(&s.dispatch_id, "idle").await;
    assert_eq!((s.input_tokens, s.output_tokens), (20, 4));
    r.core.queue_command(&s.id, "stop", &[]).await.unwrap();
    let s = r.session(&s.dispatch_id, "ended").await;
    assert_eq!(s.end_reason, "user_stop");
    until("the screen closes", async || {
        (!r.hub.screen_live(&s.id)).then_some(())
    })
    .await;
}

#[tokio::test(flavor = "multi_thread")]
async fn what_its_screen_asks_waits_for_the_owner() {
    let r = rig().await;
    std::fs::write(r.work.join("repo/ask-trust"), "").unwrap();
    let s = r.start("write a note", "waiting").await;
    assert!(asks(&r, &s).await.1.contains("trust"));
    assert!(r.texts(&s).await.is_empty(), "nothing is typed into it");
    answer(&r, &s, "trust").await;
    says(&r, &s, "user: write a note").await;
    assert!(asks(&r, &s).await.1.contains("create note.txt"));
    answer(&r, &s, "allow_once").await;
    says(&r, &s, "assistant: wrote it").await;
    r.core
        .queue_prompt_from(&s.id, "write another", "owner")
        .await
        .unwrap();
    answer(&r, &s, "deny").await;
    says(&r, &s, "assistant: was told no").await;
}

#[tokio::test(flavor = "multi_thread")]
async fn a_key_answers_on_the_screen_and_closes_the_question() {
    let r = rig().await;
    let s = r.start("write a note", "waiting").await;
    let allow = tui().info.allow_keys;
    assert!(
        r.core
            .harness_key(&s.id, "ctrl-c", &allow, "owner")
            .await
            .is_err()
    );
    r.core
        .harness_key(&s.id, "1", &allow, "owner")
        .await
        .unwrap();
    says(&r, &s, "assistant: wrote it").await;
    let s = r.session(&s.dispatch_id, "idle").await;
    assert_eq!(s.pending_question_id, "");
}

#[tokio::test(flavor = "multi_thread")]
async fn stopping_never_answers_the_question_that_is_up() {
    let r = rig().await;
    let s = r.start("write a note", "waiting").await;
    r.core.queue_command(&s.id, "stop", &[]).await.unwrap();
    r.session(&s.dispatch_id, "ended").await;
    let all = r.texts(&s).await;
    assert!(!all.iter().any(|t| t.contains("wrote it")), "{all:?}");
}

#[tokio::test(flavor = "multi_thread")]
async fn stopping_takes_what_it_started_along() {
    let r = rig().await;
    let s = r.start("hang on", "live").await;
    let pid = r.child().await;
    kls_core::control::stop(&r.core, "test").await.unwrap();
    r.session(&s.dispatch_id, "ended").await;
    gone(pid).await;
}

#[tokio::test(flavor = "multi_thread")]
async fn a_window_that_dies_says_what_it_last_showed() {
    let r = rig().await;
    let s = r.start("crash now", "ended").await;
    assert_eq!(s.end_reason, "error");
    let last = r.texts(&s).await.pop().unwrap();
    assert!(last.contains("the disk is full"), "{last}");
}

#[tokio::test(flavor = "multi_thread")]
async fn the_setting_chooses_and_a_session_may_choose_otherwise() {
    let mut r = Rig::with(vec![tui()], None).await;
    let f = tui();
    let host = Host {
        hub: r.hub.clone(),
        home: r.tmp.path().into(),
        fixed: None,
    };
    let terminal = |h: How| matches!(h, How::Terminal(_));
    assert!(!terminal(host.how(&f, None).await.unwrap()));
    r.core
        .store()
        .set_setting(keys::MODE, TERMINAL)
        .await
        .unwrap();
    assert!(terminal(host.how(&f, None).await.unwrap()));
    assert!(!terminal(host.how(&f, Some(&JSON.into())).await.unwrap()));
    assert!(!terminal(host.how(&found(), None).await.unwrap()));
    assert!(host.how(&found(), Some(&TERMINAL.into())).await.is_err());
    r.run = "print".into();
    let e = r.ask("say hello", &r.work).await.unwrap_err().to_string();
    assert!(e.contains("does not run that way"), "{e}");
}

/// One whose transcript Keleustes does not read.
async fn unread() -> Rig {
    let mut f = tui();
    let mut l = f.launch.unwrap().clone();
    l.transcript = None;
    f.launch = Some(Box::leak(Box::new(l)));
    let mut r = Rig::with(vec![f], None).await;
    r.run = TERMINAL.into();
    r
}

#[tokio::test(flavor = "multi_thread")]
async fn without_a_transcript_the_screen_is_the_record() {
    let r = unread().await;
    // The text and its paste marks are 22 bytes: all of the first try is lost.
    std::fs::write(r.work.join("repo/slow"), "").unwrap();
    let s = r.start("say hello!", "idle").await;
    let all = r.texts(&s).await;
    assert_eq!(all[0], "user: say hello!", "{all:?}");
    assert!(all[1].starts_with("system: ready"), "{all:?}");
    let sent = std::fs::read_dir(r.tmp.path().join(".claude/projects/repo")).unwrap();
    let sent = sent.flatten().next().unwrap().path();
    let sent = std::fs::read_to_string(sent).unwrap();
    assert_eq!(
        sent.matches("say hello!").count(),
        1,
        "typed again, sent once"
    );
}

#[tokio::test(flavor = "multi_thread")]
async fn a_workflows_session_ends_with_its_work() {
    a_steps_session_ends_with_its_work(&rig().await).await;
}
