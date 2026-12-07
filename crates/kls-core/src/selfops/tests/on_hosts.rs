//! Host changes against a stand-in for belai: it previews, refuses a stale
//! preview and applies, through the same updates a real host sends.

use super::*;
use crate::gateway::{DispatchSpec, JobNeeds, JobOutcome, NodeGateway};
use crate::hosts::{
    self, HostActionRowExt, HostManage, Inventory, KINDS, ProductStatus, Toggle, Update,
};

const NODE: &str = "n1";

#[derive(Default)]
struct Gateway {
    online: Mutex<Vec<String>>,
}

#[async_trait::async_trait]
impl NodeGateway for Gateway {
    async fn online(&self) -> Vec<String> {
        self.online.lock().unwrap().clone()
    }
    async fn dispatch(&self, _node_id: &str, _spec: DispatchSpec) -> Result<String> {
        bail!("no dispatches here")
    }
    async fn job(
        &self,
        _node_id: Option<&str>,
        _kind: &str,
        _payload_json: &str,
        _needs: JobNeeds,
        _timeout_ms: i64,
    ) -> Result<JobOutcome> {
        bail!("no jobs here")
    }
}

struct Fixture {
    core: Core,
    gw: Arc<Gateway>,
    /// `agents.max_workers` on the host.
    workers: Arc<Mutex<String>>,
    _dir: tempfile::TempDir,
}

fn part(id: &str, on: bool) -> Toggle {
    Toggle {
        id: id.into(),
        scope: "user".into(),
        on,
        ..Default::default()
    }
}

async fn fixture(level: &str) -> Fixture {
    let (core, dir) = core().await;
    core.store()
        .insert_node(NODE, "build-01", &Default::default(), "serial", "tok")
        .await
        .unwrap();
    let gw = Arc::new(Gateway {
        online: Mutex::new(vec![NODE.into()]),
    });
    core.set_gateway(gw.clone());
    let inv = Inventory {
        settings_sha256: "s1".into(),
        manage: HostManage {
            host_actions: KINDS.iter().map(|(k, _)| k.to_string()).collect(),
            manage_level: level.into(),
            manage_shell: true,
        },
        products: vec![ProductStatus {
            product: "package_firewall".into(),
            parts: vec![part("npm", true), part("pip", true), part("go", false)],
            ..Default::default()
        }],
        ..Default::default()
    };
    hosts::report_inventory(&core, NODE, &inv).await.unwrap();
    let workers = Arc::new(Mutex::new("4".to_string()));
    tokio::spawn(belai(core.clone(), workers.clone()));
    Fixture {
        core,
        gw,
        workers,
        _dir: dir,
    }
}

/// Answers every queued action the way belai does.
async fn belai(core: Core, workers: Arc<Mutex<String>>) {
    loop {
        for a in core.store().host_actions_unanswered(NODE).await.unwrap() {
            let p = a.params();
            let now = workers.lock().unwrap().clone();
            let plan = match a.kind.as_str() {
                "config_set" => json!({ "kind": a.kind, "params": p, "changes":
                    [{ "key": p["key"], "from": now, "to": p["value"] }] }),
                _ => json!({ "kind": a.kind, "params": p,
                    "steps": [{ "argv": ["vulnetix", "package-firewall"] }] }),
            }
            .to_string();
            let sha = crate::library_fs::sha(&plan);
            let mut u = Update {
                action_id: a.id.clone(),
                seq: 1,
                state: "done".into(),
                ..Default::default()
            };
            if a.kind == "config_get" {
                u.result_json = json!({ "settings": { "providers": "private" }, "remote_keys":
                    [{ "key": "agents.max_workers", "value": now }] })
                .to_string();
            } else if a.dry_run {
                (u.preview_json, u.preview_sha256) = (plan, sha);
            } else if a.preview_sha256 != sha {
                u.state = "refused".into();
                u.error = "preview stale".into();
            } else if a.kind == "config_set" {
                *workers.lock().unwrap() = p["value"].clone();
            }
            hosts::apply_update(&core, NODE, u).await.unwrap();
        }
        tokio::time::sleep(std::time::Duration::from_millis(10)).await;
    }
}

const WORKERS: &str = r#"{"action":"hosts.propose","host":"build-01","change":"config_set","params":{"key":"agents.max_workers","value":8}}"#;
const FIREWALL: &str = r#"{"action":"hosts.propose","host":"build-01","change":"product_configure","params":{"product":"package_firewall","on":["go"],"off":["pip"]}}"#;

#[tokio::test]
async fn a_host_setting_is_previewed_applied_and_put_back() {
    let f = fixture("config").await;
    let mut s = propose(&f.core, WORKERS).await;
    let p = s.pending.as_ref().unwrap();
    assert!(
        p.preview.contains("agents.max_workers: 4 → 8"),
        "{}",
        p.preview
    );
    assert_eq!(p.confirm(), None);
    assert_eq!(*f.workers.lock().unwrap(), "4");
    s.decide_with(&f.core, true, "", script(&["Done."]))
        .await
        .unwrap();
    assert_eq!(*f.workers.lock().unwrap(), "8", "{}", note(&s));

    let back = r#"{"action":"hosts.restore","host":"build-01"}"#;
    let mut s = propose(&f.core, back).await;
    s.decide_with(&f.core, true, "", script(&["Back."]))
        .await
        .unwrap();
    assert_eq!(*f.workers.lock().unwrap(), "4", "{}", note(&s));

    // Changed on the host since: the old value is not put over it.
    *f.workers.lock().unwrap() = "6".into();
    let s = propose(&f.core, back).await;
    assert!(
        s.pending.is_none() && note(&s).contains("changed again"),
        "{}",
        note(&s)
    );
}

#[tokio::test]
async fn a_preview_the_host_moved_past_is_refused() {
    let f = fixture("config").await;
    let mut s = propose(&f.core, WORKERS).await;
    *f.workers.lock().unwrap() = "6".into();
    s.decide_with(&f.core, true, "", script(&["Oh."]))
        .await
        .unwrap();
    assert!(
        note(&s).contains("not applied") && note(&s).contains("stale"),
        "{}",
        note(&s)
    );
    assert_eq!(*f.workers.lock().unwrap(), "6");
}

#[tokio::test]
async fn a_firewall_change_needs_the_host_name_from_the_person() {
    let f = fixture("provision").await;
    let mut s = propose(&f.core, FIREWALL).await;
    let p = s.pending.as_ref().unwrap();
    // npm is not named and stays on.
    for want in ["go: off → on", "pip: on → off", "on after this: go, npm"] {
        assert!(p.preview.contains(want), "{want}: {}", p.preview);
    }
    assert_eq!(p.confirm(), Some("build-01"));
    for wrong in ["", "build-02"] {
        assert!(
            s.decide_with(&f.core, true, wrong, script(&[]))
                .await
                .is_err()
        );
        assert!(s.pending.is_some(), "still waiting");
    }
    s.decide_with(&f.core, true, "build-01", script(&["Done."]))
        .await
        .unwrap();
    assert!(
        note(&s).contains("applied: done on build-01"),
        "{}",
        note(&s)
    );
}

#[tokio::test]
async fn what_the_host_or_the_switches_forbid_is_never_proposed() {
    let f = fixture("config").await;
    let refused = async |json: &str, why: &str| {
        let s = propose(&f.core, json).await;
        assert!(s.pending.is_none(), "{json}");
        assert!(note(&s).contains(why), "{json}: {}", note(&s));
    };
    let change = |change: &str, params: &str| {
        format!(
            r#"{{"action":"hosts.propose","host":"build-01","change":"{change}","params":{params}}}"#
        )
    };
    refused(FIREWALL, "host gate").await;
    refused(
        &change("shell_exec", r#"{"argv_json":"[]"}"#),
        "change is one of",
    )
    .await;
    refused(
        &change("product_uninstall", r#"{"product":"cli"}"#),
        "change is one of",
    )
    .await;
    refused(
        &change(
            "product_install",
            r#"{"product":"cli","confirm_name":"build-01"}"#,
        ),
        "not confirm_name",
    )
    .await;
    refused(&change("product_install", r#"{"product":"broker"}"#), "cli").await;

    crate::control::set_a2a_blackout(&f.core, true, "quiet", "owner")
        .await
        .unwrap();
    let a2a = change("config_set", r#"{"key":"a2a.enabled","value":false}"#);
    refused(&a2a, "blackout").await;
    f.gw.online.lock().unwrap().clear();
    refused(WORKERS, "offline").await;
}

#[tokio::test]
async fn a_read_returns_only_the_settings_that_can_be_changed() {
    let f = fixture("read").await;
    let v = json!({ "action": "hosts.read", "host": "build-01" });
    let got = super::super::hosts::read(&f.core, &v).await.unwrap();
    assert_eq!(got["settings"][0]["key"], "agents.max_workers");
    assert!(!got.to_string().contains("private"));
    let all = super::super::hosts::list(&f.core).await.unwrap();
    assert_eq!(
        (&all[0]["name"], &all[0]["allows"]),
        (&json!("build-01"), &json!("read"))
    );
}
