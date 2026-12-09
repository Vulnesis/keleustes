//! The service on a fake package manager: what is installed when, what is
//! audited, and what the kill switch and the settings hold back.

use super::*;
use async_trait::async_trait;
use kls_update::Ran;
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};

/// A Scoop root (plain files, so it works on every platform) with belai
/// 0.5.1 and Keleustes as running, and newer ones in the bucket.
struct Scoop {
    dir: tempfile::TempDir,
    fails: AtomicBool,
    ran: Mutex<Vec<String>>,
}

impl Scoop {
    fn new() -> Self {
        let s = Scoop {
            dir: tempfile::tempdir().unwrap(),
            fails: AtomicBool::new(false),
            ran: Mutex::default(),
        };
        s.put("shims/scoop", "");
        for (app, bin, v) in [
            ("belai", "belai", "0.5.1"),
            ("keleustes", "keleustes", env!("CARGO_PKG_VERSION")),
        ] {
            s.put(&format!("apps/{app}/current/{bin}"), v);
            s.put(
                &format!("apps/{app}/current/install.json"),
                r#"{"bucket":"vulnesis"}"#,
            );
        }
        s.offer("belai", "0.5.2");
        s.offer("keleustes", "99.0.0");
        s
    }

    fn root(&self) -> PathBuf {
        std::fs::canonicalize(self.dir.path()).unwrap()
    }

    fn put(&self, p: &str, text: &str) {
        let p = self.root().join(p);
        std::fs::create_dir_all(p.parent().unwrap()).unwrap();
        std::fs::write(p, text).unwrap();
    }

    fn offer(&self, app: &str, v: &str) {
        self.put(
            &format!("buckets/vulnesis/bucket/{app}.json"),
            &format!(r#"{{"version":"{v}"}}"#),
        );
    }

    fn programs(&self) -> Vec<(Component, PathBuf)> {
        vec![
            (
                Component::Keleustes,
                self.root().join("apps/keleustes/current/keleustes"),
            ),
            (
                Component::Belai,
                self.root().join("apps/belai/current/belai"),
            ),
        ]
    }

    fn count(&self, what: &str) -> usize {
        let ran = self.ran.lock().unwrap();
        ran.iter().filter(|c| c.as_str() == what).count()
    }
}

#[async_trait]
impl Sys for Scoop {
    fn os(&self) -> &str {
        "linux"
    }
    async fn run(&self, argv: &[String], _: &[(&str, &str)], _: Duration) -> Result<Ran> {
        let ok = |out: String| Ran { code: Some(0), out };
        if argv[1] == "--version" {
            return Ok(ok(std::fs::read_to_string(&argv[0])?));
        }
        let line = argv[1..].join(" ");
        self.ran.lock().unwrap().push(line.clone());
        let apps = [("belai", "0.5.2"), ("keleustes", "99.0.0")];
        if let Some((app, v)) = apps.iter().find(|(a, _)| line == format!("update {a}")) {
            if self.fails.load(Ordering::SeqCst) {
                return Ok(Ran {
                    code: Some(1),
                    out: "network \u{1b}[31mdown".into(),
                });
            }
            self.put(&format!("apps/{app}/current/{app}"), v);
        }
        Ok(ok(String::new()))
    }
    async fn fetch(&self, _: &str, _: usize) -> Result<Option<Vec<u8>>> {
        Ok(None)
    }
    async fn redirect(&self, _: &str) -> Result<Option<String>> {
        Ok(None)
    }
    async fn download(&self, _: &str, _: &Path) -> Result<String> {
        anyhow::bail!("no downloads here")
    }
}

struct T {
    core: Core,
    sys: Arc<Scoop>,
    dir: tempfile::TempDir,
}

impl T {
    async fn new() -> T {
        let dir = tempfile::tempdir().unwrap();
        T {
            core: Core::open(dir.path(), None).await.unwrap(),
            sys: Arc::new(Scoop::new()),
            dir,
        }
    }

    async fn check(&self, trigger: Trigger, install: bool) -> View {
        let o = Options {
            trigger,
            install,
            only: None,
        };
        let lock = self.dir.path().join("update.lock");
        check_with(&self.core, &*self.sys, &lock, &self.sys.programs(), o)
            .await
            .unwrap()
    }

    async fn installs(&self) -> Vec<kls_store::audit::LedgerEntry> {
        let all = self.core.audit_entries(&Default::default()).await.unwrap();
        all.into_iter()
            .filter(|e| e.kind == "update.install")
            .collect()
    }

    async fn ready(&self) -> Vec<String> {
        let evs = self.core.store().recent_events(500).await.unwrap();
        evs.into_iter()
            .filter(|e| e.kind == kinds::READY)
            .map(|e| e.subject)
            .collect()
    }
}

fn state(v: &View, c: Component) -> State {
    v.item(c).unwrap().state.clone()
}

#[tokio::test]
async fn installs_in_the_background_and_audits() {
    let t = T::new().await;
    let v = t.check(Trigger::Auto, true).await;
    let belai = v.item(Component::Belai).unwrap();
    assert_eq!(
        (belai.found.installed.as_str(), belai.found.next.as_str()),
        ("0.5.2", "")
    );
    let log = t.installs().await;
    assert_eq!(log.len(), 1);
    assert_eq!(
        (log[0].actor.as_str(), &log[0].payload["outcome"]),
        ("keleustes", &json!("ok"))
    );
    assert_eq!(log[0].payload["from"], "0.5.1");
    assert_eq!(log[0].payload["to"], "0.5.2");
    assert_eq!(log[0].payload["channel"], "scoop");
    // One catalogue refresh served both programs.
    assert_eq!(t.sys.count("update"), 1);
}

#[tokio::test]
async fn scoop_updates_the_running_app_at_relaunch_and_says_so_once() {
    let t = T::new().await;
    let v = t.check(Trigger::Auto, true).await;
    let app = v.relaunch().expect("a relaunch is offered");
    assert_eq!(app.target(), "99.0.0");
    assert_eq!(app.found.installed, env!("CARGO_PKG_VERSION"));
    assert_eq!(t.sys.count("update keleustes"), 0, "not while it runs");
    assert_eq!(t.sys.count("download vulnesis/keleustes"), 1);
    t.check(Trigger::Auto, true).await;
    assert_eq!(t.ready().await, ["keleustes"], "announced once");
}

#[tokio::test]
async fn the_helper_updates_the_closed_app_and_the_next_start_audits_it() {
    let t = T::new().await;
    let data = t.core.data_dir().to_path_buf();
    let lock = t.dir.path().join("update.lock");
    let app = |v: &View| v.item(Component::Keleustes).unwrap().clone();
    let v = t.check(Trigger::Auto, true).await;
    let audited = || async {
        let mut all = t.installs().await;
        all.retain(|e| e.subject["component"] == "keleustes");
        all
    };

    // Stopped: refused before anything closes.
    crate::control::stop(&t.core, "incident").await.unwrap();
    assert!(handoff::prepare(&t.core, &app(&v)).await.is_err());
    assert!(handoff::pending(&data).is_none());
    assert_eq!(audited().await[0].payload["outcome"], "refused");
    crate::control::resume(&t.core).await.unwrap();

    // A failure is shown, and not offered again at once.
    t.sys.fails.store(true, Ordering::SeqCst);
    handoff::prepare(&t.core, &app(&v)).await.unwrap();
    handoff::settle(&t.core).await.unwrap();
    assert!(
        handoff::pending(&data).is_some(),
        "the helper is still at it"
    );
    handoff::apply(&data, &*t.sys, &lock).await.unwrap();
    handoff::settle(&t.core).await.unwrap();
    let v = t.check(Trigger::Auto, true).await;
    assert_eq!(app(&v).state, State::Failed);
    assert!(app(&v).found.error.contains("network"));
    assert_eq!(audited().await.len(), 2);

    // A person looks again, and it works.
    t.sys.fails.store(false, Ordering::SeqCst);
    let v = t.check(Trigger::Owner, true).await;
    handoff::prepare(&t.core, v.relaunch().expect("offered again"))
        .await
        .unwrap();
    let n = handoff::apply(&data, &*t.sys, &lock).await.unwrap();
    assert_eq!((n.to.as_str(), n.error.as_deref()), ("99.0.0", Some("")));
    handoff::settle(&t.core).await.unwrap();
    let log = audited().await;
    assert_eq!(log.len(), 3);
    let ok: Vec<_> = log
        .iter()
        .filter(|e| e.payload["outcome"] == "ok")
        .collect();
    assert_eq!((ok.len(), ok[0].actor.as_str()), (1, "owner"));
    // Once: the note is gone.
    handoff::settle(&t.core).await.unwrap();
    assert_eq!(audited().await.len(), 3);
    assert!(handoff::apply(&data, &*t.sys, &lock).await.is_err());
}

#[tokio::test]
async fn with_installs_off_updates_are_only_shown() {
    let t = T::new().await;
    let v = t.check(Trigger::Auto, false).await;
    assert_eq!(state(&v, Component::Belai), State::Available);
    assert_eq!(state(&v, Component::Keleustes), State::Available);
    assert!(t.installs().await.is_empty());
    assert_eq!(t.sys.count("update belai"), 0);
}

#[tokio::test]
async fn the_kill_switch_holds_installs_and_the_refusal_is_audited() {
    let t = T::new().await;
    crate::control::stop(&t.core, "incident").await.unwrap();
    for trigger in [Trigger::Auto, Trigger::Owner] {
        let v = t.check(trigger, true).await;
        assert_eq!(state(&v, Component::Belai), State::Failed);
    }
    assert_eq!(t.sys.count("update belai"), 0);
    let log = t.installs().await;
    assert_eq!(log.len(), 2);
    assert!(log.iter().all(|e| e.payload["outcome"] == "refused"));
    // Released: the next check installs, with no wait left over.
    crate::control::resume(&t.core).await.unwrap();
    let v = t.check(Trigger::Auto, true).await;
    assert_eq!(v.item(Component::Belai).unwrap().found.installed, "0.5.2");
}

#[tokio::test]
async fn a_failed_version_waits_unless_a_person_asks_or_a_newer_one_comes() {
    let t = T::new().await;
    t.sys.fails.store(true, Ordering::SeqCst);
    let v = t.check(Trigger::Auto, true).await;
    let e = &v.item(Component::Belai).unwrap().found.error;
    assert!(e.contains("network") && !e.contains('\u{1b}'), "{e:?}");
    t.check(Trigger::Auto, true).await;
    assert_eq!(t.sys.count("update belai"), 1, "not tried again at once");
    assert_eq!(
        state(&view(&t.core).await, Component::Belai),
        State::Failed,
        "still shown as failed"
    );
    t.check(Trigger::Owner, true).await;
    assert_eq!(t.sys.count("update belai"), 2, "a person asked");
    t.sys.offer("belai", "0.5.3");
    t.check(Trigger::Auto, true).await;
    assert_eq!(t.sys.count("update belai"), 3, "another version");
    assert_eq!(retry_ms(1), 6 * HOUR_MS);
    assert_eq!(retry_ms(2), 12 * HOUR_MS);
    assert_eq!(retry_ms(60), MAX_RETRY_MS);
}

#[tokio::test]
async fn waits_its_turn_for_another_programs_update() {
    let t = T::new().await;
    let lock = t.dir.path().join("update.lock");
    let held = kls_update::lock::take(&lock, Duration::ZERO).await.unwrap();
    let core = &t.core;
    let (v, _) = tokio::join!(t.check(Trigger::Auto, true), async {
        tokio::time::sleep(Duration::from_millis(400)).await;
        assert_eq!(t.sys.count("update belai"), 0);
        drop(held);
        let _ = core;
    });
    assert_eq!(v.item(Component::Belai).unwrap().found.installed, "0.5.2");
}

#[test]
fn a_relaunch_is_due_exactly_while_the_running_one_is_older() {
    let f = Found {
        component: Component::Belai,
        path: "/b/belai".into(),
        channel: "release".into(),
        installed: "0.5.2".into(),
        next: String::new(),
        at_relaunch: false,
        blocked: String::new(),
        command: String::new(),
        error: String::new(),
    };
    assert_eq!(state_of(&f, "0.5.1", false), State::Relaunch);
    assert_eq!(state_of(&f, "0.5.2", false), State::Current);
    assert_eq!(state_of(&f, "0.6.0", false), State::Current);
    assert_eq!(state_of(&f, "", false), State::Current, "does not run");
    assert_eq!(state_of(&f, "0.5.1", true), State::Installing);
}
