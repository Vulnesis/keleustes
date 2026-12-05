//! Per-request usage (the shape of belai's `run.UsageEvent`), drained off
//! the request path. The proxy hands each finished request to a bounded
//! queue with `try_send`; this task turns each into one `usage` log line
//! (JSON of ids and numbers, never a prompt or a reply) that Keleustes
//! stores in `llm_usage` and rolls into `usage_rows`.

use serde::{Deserialize, Serialize};
use tokio::sync::mpsc;

use crate::logs::LogHub;

pub const QUEUE: usize = 10_000;

#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
pub struct Usage {
    pub req_id: String,
    pub provider_id: String,
    pub model: String,
    /// SHA-256 of the client key: which grant used the model.
    pub key_sha256: String,
    pub session_id: String,
    pub path: String,
    pub status: u16,
    pub prompt_tokens: u64,
    pub completion_tokens: u64,
    pub ttft_ms: u32,
    pub total_ms: u32,
    pub bytes_out: u64,
    pub at_ms: i64,
}

pub fn channel() -> (mpsc::Sender<Usage>, mpsc::Receiver<Usage>) {
    mpsc::channel(QUEUE)
}

/// Runs until every sender is dropped.
pub async fn drain(mut rx: mpsc::Receiver<Usage>, logs: LogHub) {
    while let Some(mut u) = rx.recv().await {
        u.session_id
            .retain(|c| c.is_ascii_alphanumeric() || c == '-' || c == '_');
        if let Ok(s) = serde_json::to_string(&u) {
            logs.push("usage", "info", &s);
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[tokio::test]
    async fn usage_becomes_one_clean_log_line() {
        let d = tempfile::tempdir().unwrap();
        let (hub, _q) = LogHub::new(d.path());
        let (tx, rx) = channel();
        tx.try_send(Usage {
            req_id: "r1".into(),
            session_id: "abc\u{1b}[2J;x".into(),
            completion_tokens: 9,
            ..Default::default()
        })
        .unwrap();
        drop(tx);
        drain(rx, hub.clone()).await;
        let l = hub.tail("usage", 5);
        assert_eq!(l.len(), 1);
        let u: Usage = serde_json::from_str(&l[0].text).unwrap();
        assert_eq!(u.session_id, "abc2Jx");
        assert_eq!(u.completion_tokens, 9);
    }
}
