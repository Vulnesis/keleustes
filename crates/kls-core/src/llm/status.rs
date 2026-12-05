//! A broker's status frame: GPUs, memory, its servers and downloads.
//! Stored as the latest snapshot per broker, sampled into per-minute
//! metrics, and diffed so a server changing state is an event.

use anyhow::Result;
use serde::{Deserialize, Serialize};
use serde_json::json;

use super::kinds;
use crate::Core;

#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct Gpu {
    pub backend: String,
    pub name: String,
    pub vram_total: u64,
    pub vram_free: u64,
    pub util_pct: u32,
    pub driver: String,
}

#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct ModelServer {
    pub provider_id: String,
    pub profile_id: String,
    pub runtime: String,
    /// "stopped", "starting", "loading", "ready", "degraded", "crashed".
    pub state: String,
    pub pid: u32,
    pub port: u32,
    pub served_model_name: String,
    pub max_model_len: u64,
    pub in_flight: u32,
    pub queued: u32,
    pub tok_s: f32,
    pub ttft_p50_ms: u32,
    pub last_error_class: String,
    pub sandboxed: bool,
    pub requests: u64,
    pub errors: u64,
    pub base_url: String,
    pub load_pct: u32,
}

#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct ModelDownload {
    pub repo: String,
    pub file: String,
    pub bytes: u64,
    pub total: u64,
    pub state: String,
    pub error: String,
}

#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct LocalModel {
    pub key: String,
    pub bytes: u64,
    pub path: String,
}

#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct BrokerStatus {
    pub at_ms: i64,
    pub version: String,
    pub gpus: Vec<Gpu>,
    pub ram_free: u64,
    pub disk_free: u64,
    pub servers: Vec<ModelServer>,
    pub downloads: Vec<ModelDownload>,
    pub models: Vec<LocalModel>,
}

#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct BrokerRuntime {
    pub id: String,
    pub installed: bool,
    pub version: String,
    pub path: String,
    pub runner: String,
}

#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct BrokerCaps {
    pub version: String,
    pub runtimes: Vec<BrokerRuntime>,
    pub sandbox: bool,
    pub features: Vec<String>,
    pub gpus: Vec<Gpu>,
    pub ram_bytes: u64,
    pub proxy_url: String,
}

/// Bounds a frame from the wire: lists capped, strings trimmed.
pub fn bound(mut s: BrokerStatus) -> BrokerStatus {
    fn cut(v: &mut String, n: usize) {
        if v.len() > n {
            let mut i = n;
            while !v.is_char_boundary(i) {
                i -= 1;
            }
            v.truncate(i);
        }
        v.retain(|c| !c.is_control());
    }
    s.gpus.truncate(16);
    s.servers.truncate(32);
    s.downloads.truncate(32);
    s.models.truncate(256);
    cut(&mut s.version, 40);
    for g in &mut s.gpus {
        cut(&mut g.backend, 16);
        cut(&mut g.name, 120);
        cut(&mut g.driver, 40);
        g.util_pct = g.util_pct.min(100);
    }
    for v in &mut s.servers {
        for f in [
            &mut v.provider_id,
            &mut v.profile_id,
            &mut v.runtime,
            &mut v.state,
            &mut v.served_model_name,
            &mut v.last_error_class,
        ] {
            cut(f, 120);
        }
        cut(&mut v.base_url, 200);
        v.load_pct = v.load_pct.min(100);
        if !v.tok_s.is_finite() || v.tok_s < 0.0 {
            v.tok_s = 0.0;
        }
    }
    for d in &mut s.downloads {
        cut(&mut d.repo, 120);
        cut(&mut d.file, 200);
        cut(&mut d.state, 20);
        cut(&mut d.error, 200);
    }
    for m in &mut s.models {
        cut(&mut m.key, 200);
        cut(&mut m.path, 300);
    }
    s
}

fn state_kind(state: &str) -> Option<&'static str> {
    Some(match state {
        "ready" => kinds::SERVER_READY,
        "degraded" => kinds::SERVER_DEGRADED,
        "crashed" => kinds::SERVER_CRASHED,
        "stopped" => kinds::SERVER_STOPPED,
        "starting" | "loading" => kinds::SERVER_STARTING,
        _ => return None,
    })
}

impl Core {
    /// Applies a broker's status frame.
    pub async fn broker_status_apply(&self, node_id: &str, s: BrokerStatus) -> Result<()> {
        let s = bound(s);
        let store = self.store();
        let prev: Option<BrokerStatus> = store
            .broker_status(node_id)
            .await?
            .and_then(|r| serde_json::from_str(&r.status_json).ok());
        let now = kls_store::now_ms();
        store
            .put_broker_status(node_id, now, &serde_json::to_string(&s)?)
            .await?;
        let gpu_util = if s.gpus.is_empty() {
            0.0
        } else {
            s.gpus.iter().map(|g| g.util_pct as f64).sum::<f64>() / s.gpus.len() as f64
        };
        let vram_used: u64 = s
            .gpus
            .iter()
            .map(|g| g.vram_total.saturating_sub(g.vram_free))
            .sum();
        for v in &s.servers {
            store
                .put_broker_metric(&kls_store::llm::BrokerMetric {
                    node_id: node_id.into(),
                    provider_id: v.provider_id.clone(),
                    at: now,
                    gpu_util,
                    vram_used: vram_used as i64,
                    in_flight: v.in_flight as i64,
                    queued: v.queued as i64,
                    tok_s: v.tok_s as f64,
                    ttft_p50_ms: v.ttft_p50_ms as i64,
                    requests: v.requests as i64,
                    errors: v.errors as i64,
                })
                .await?;
            let before = prev
                .as_ref()
                .and_then(|p| p.servers.iter().find(|x| x.provider_id == v.provider_id))
                .map(|x| x.state.as_str());
            if before != Some(v.state.as_str())
                && !(before == Some("loading") && v.state == "starting")
                && !(before == Some("starting") && v.state == "loading")
                && let Some(kind) = state_kind(&v.state)
            {
                self.emit(
                    kind,
                    node_id,
                    &json!({
                        "provider": v.provider_id,
                        "profile": v.profile_id,
                        "runtime": v.runtime,
                        "class": v.last_error_class,
                        "sandboxed": v.sandboxed,
                    }),
                )
                .await?;
            }
        }
        // A server that vanished from the frame stopped.
        if let Some(p) = &prev {
            for old in &p.servers {
                if old.state != "stopped"
                    && !s.servers.iter().any(|v| v.provider_id == old.provider_id)
                {
                    self.emit(
                        kinds::SERVER_STOPPED,
                        node_id,
                        &json!({ "provider": old.provider_id }),
                    )
                    .await?;
                }
            }
        }
        Ok(())
    }

    /// Stores the capabilities a broker advertised.
    pub async fn broker_caps_apply(&self, node_id: &str, caps: &BrokerCaps) -> Result<()> {
        self.store()
            .put_broker_caps(node_id, &serde_json::to_string(caps)?)
            .await
    }

    /// The latest status of a broker, if it has sent one.
    pub async fn broker_status_of(
        &self,
        node_id: &str,
    ) -> Result<Option<(i64, BrokerStatus, BrokerCaps)>> {
        Ok(self.store().broker_status(node_id).await?.map(|r| {
            (
                r.at,
                serde_json::from_str(&r.status_json).unwrap_or_default(),
                serde_json::from_str(&r.caps_json).unwrap_or_default(),
            )
        }))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn frames_are_bounded() {
        let s = BrokerStatus {
            version: "v".repeat(100),
            servers: vec![
                ModelServer {
                    state: "ready\u{1b}[2J".into(),
                    tok_s: f32::NAN,
                    load_pct: 900,
                    ..Default::default()
                };
                40
            ],
            ..Default::default()
        };
        let b = bound(s);
        assert_eq!(b.version.len(), 40);
        assert_eq!(b.servers.len(), 32);
        assert_eq!(b.servers[0].state, "ready[2J");
        assert_eq!(b.servers[0].tok_s, 0.0);
        assert_eq!(b.servers[0].load_pct, 100);
    }

    #[tokio::test]
    async fn state_changes_become_events_and_metrics_are_kept() {
        let dir = tempfile::tempdir().unwrap();
        let core = Core::open(dir.path(), None).await.unwrap();
        let mk = |state: &str| BrokerStatus {
            servers: vec![ModelServer {
                provider_id: "gemma".into(),
                state: state.into(),
                tok_s: 12.5,
                ..Default::default()
            }],
            ..Default::default()
        };
        core.broker_status_apply("n1", mk("loading")).await.unwrap();
        core.broker_status_apply("n1", mk("ready")).await.unwrap();
        core.broker_status_apply("n1", mk("ready")).await.unwrap();
        core.broker_status_apply("n1", BrokerStatus::default())
            .await
            .unwrap();
        let evs = core.store().recent_events(50).await.unwrap();
        let k: Vec<&str> = evs
            .iter()
            .map(|e| e.kind.as_str())
            .filter(|k| k.starts_with("broker.server"))
            .collect();
        assert_eq!(k.iter().filter(|x| **x == kinds::SERVER_READY).count(), 1);
        assert_eq!(
            k.iter().filter(|x| **x == kinds::SERVER_STARTING).count(),
            1
        );
        assert_eq!(k.iter().filter(|x| **x == kinds::SERVER_STOPPED).count(), 1);
        let m = core.store().broker_metrics("n1", "gemma", 0).await.unwrap();
        assert!(!m.is_empty());
        assert_eq!(m[0].tok_s, 12.5);
    }
}
