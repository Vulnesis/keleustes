//! The broker's audit facts: belai's `belai-audit-v1` hash chain (belai
//! `internal/audit`), uploaded as a host audit stream with
//! `Sessions.Audit`.
//!
//! Every event is a harness fact: a closed kind, identifier-shaped strings
//! and a closed set of data keys. A model's prompt, reply or a log line never
//! becomes an event. Each event's hash covers its canonical text, which
//! includes the previous hash, so a gap or an edit is visible to Keleustes.

use std::collections::BTreeMap;
use std::io::{BufRead, Write};
use std::path::{Path, PathBuf};
use std::sync::Mutex;

use anyhow::{Context, Result};
use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};

pub const CANONICAL_VERSION: &str = "belai-audit-v1";

/// The broker's event kinds (scope "host").
pub const KINDS: [&str; 14] = [
    "broker.started",
    "broker.card_fetched",
    "broker.model_pulled",
    "broker.model_removed",
    "broker.server_started",
    "broker.server_ready",
    "broker.server_stopped",
    "broker.server_crashed",
    "broker.profile_switched",
    "broker.auth_refused",
    "broker.nonce_tampered",
    "broker.key_rotated",
    "broker.updated",
    "broker.relaunched",
];

/// Data keys an event may carry.
pub const DATA_KEYS: [&str; 16] = [
    "provider", "profile", "runtime", "repo", "revision", "bytes", "files", "class", "exit",
    "port", "count", "mode", "sandbox", "version", "action", "reason",
];

#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct Event {
    pub seq: i64,
    pub at: i64,
    pub scope: String,
    pub kind: String,
    #[serde(default, skip_serializing_if = "String::is_empty")]
    pub hostname: String,
    #[serde(default, skip_serializing_if = "String::is_empty")]
    pub actor_kind: String,
    #[serde(default, skip_serializing_if = "String::is_empty")]
    pub actor: String,
    #[serde(default, skip_serializing_if = "String::is_empty")]
    pub crew: String,
    #[serde(default, skip_serializing_if = "String::is_empty")]
    pub session_id: String,
    #[serde(default, skip_serializing_if = "String::is_empty")]
    pub item_id: String,
    #[serde(default, skip_serializing_if = "String::is_empty")]
    pub repo: String,
    #[serde(default, skip_serializing_if = "String::is_empty")]
    pub branch: String,
    #[serde(default, skip_serializing_if = "String::is_empty")]
    pub commit: String,
    #[serde(default, skip_serializing_if = "String::is_empty")]
    pub base_commit: String,
    #[serde(default, skip_serializing_if = "String::is_empty")]
    pub vuln_id: String,
    #[serde(default, skip_serializing_if = "String::is_empty")]
    pub seen_ref: String,
    #[serde(default, skip_serializing_if = "String::is_empty")]
    pub verdict: String,
    #[serde(default, skip_serializing_if = "String::is_empty")]
    pub outcome: String,
    #[serde(default, skip_serializing_if = "BTreeMap::is_empty")]
    pub data: BTreeMap<String, String>,
    pub prev: String,
    pub hash: String,
}

/// belai's `audit.Canonical`: one `key=value` line per field in a fixed
/// order, then the data keys sorted.
pub fn canonical(e: &Event) -> String {
    let mut out = format!("{CANONICAL_VERSION}\n");
    for (k, v) in [
        ("prev", e.prev.clone()),
        ("seq", e.seq.to_string()),
        ("at", e.at.to_string()),
        ("scope", e.scope.clone()),
        ("kind", e.kind.clone()),
        ("hostname", e.hostname.clone()),
        ("actorKind", e.actor_kind.clone()),
        ("actor", e.actor.clone()),
        ("crew", e.crew.clone()),
        ("sessionId", e.session_id.clone()),
        ("itemId", e.item_id.clone()),
        ("repo", e.repo.clone()),
        ("branch", e.branch.clone()),
        ("commit", e.commit.clone()),
        ("baseCommit", e.base_commit.clone()),
        ("vulnId", e.vuln_id.clone()),
        ("seenRef", e.seen_ref.clone()),
        ("verdict", e.verdict.clone()),
        ("outcome", e.outcome.clone()),
    ] {
        out.push_str(k);
        out.push('=');
        out.push_str(&v);
        out.push('\n');
    }
    for (k, v) in &e.data {
        out.push_str("d.");
        out.push_str(k);
        out.push('=');
        out.push_str(v);
        out.push('\n');
    }
    out
}

pub fn hash_of(e: &Event) -> String {
    hex::encode(Sha256::digest(canonical(e).as_bytes()))
}

/// belai's `audit.Clean`: `[A-Za-z0-9._:/@+-]`, anything else becomes `-`,
/// at most 256 bytes.
pub fn clean(s: &str) -> String {
    let mut out = String::new();
    for c in s.trim().chars() {
        if out.len() >= 256 {
            break;
        }
        if c.is_ascii_alphanumeric() || "._:/@+-".contains(c) {
            out.push(c);
        } else {
            out.push('-');
        }
    }
    out
}

/// A fact before it is chained.
#[derive(Clone, Debug, Default)]
pub struct Fact {
    pub kind: &'static str,
    pub actor_kind: &'static str,
    pub actor: String,
    pub outcome: String,
    pub data: Vec<(&'static str, String)>,
}

impl Fact {
    pub fn new(kind: &'static str) -> Self {
        Fact {
            kind,
            actor_kind: "harness",
            ..Default::default()
        }
    }

    pub fn outcome(mut self, o: impl Into<String>) -> Self {
        self.outcome = o.into();
        self
    }

    pub fn with(mut self, k: &'static str, v: impl ToString) -> Self {
        self.data.push((k, v.to_string()));
        self
    }
}

struct Head {
    seq: i64,
    hash: String,
}

/// The append-only chain file, one JSON event per line.
pub struct Chain {
    path: PathBuf,
    hostname: String,
    head: Mutex<Head>,
}

impl Chain {
    pub fn open(path: &Path, hostname: &str) -> Result<Self> {
        if let Some(d) = path.parent() {
            std::fs::create_dir_all(d)?;
        }
        let mut head = Head {
            seq: -1,
            hash: String::new(),
        };
        if let Ok(f) = std::fs::File::open(path) {
            for line in std::io::BufReader::new(f).lines().map_while(Result::ok) {
                if let Ok(e) = serde_json::from_str::<Event>(&line) {
                    head = Head {
                        seq: e.seq,
                        hash: e.hash,
                    };
                }
            }
        }
        Ok(Chain {
            path: path.to_path_buf(),
            hostname: clean(hostname),
            head: Mutex::new(head),
        })
    }

    /// Chains and appends a fact; returns the event. A fact of an unknown
    /// kind or with an unknown data key is a programming error and is
    /// refused.
    pub fn record(&self, f: Fact) -> Result<Event> {
        anyhow::ensure!(KINDS.contains(&f.kind), "unknown audit kind {}", f.kind);
        let mut data = BTreeMap::new();
        for (k, v) in f.data {
            anyhow::ensure!(DATA_KEYS.contains(&k), "unknown audit data key {k}");
            data.insert(k.to_string(), clean(&v));
        }
        let mut head = self.head.lock().unwrap();
        let mut e = Event {
            seq: head.seq + 1,
            at: crate::nonce::now_ms(),
            scope: "host".into(),
            kind: f.kind.into(),
            hostname: self.hostname.clone(),
            actor_kind: f.actor_kind.into(),
            actor: clean(&f.actor),
            outcome: clean(&f.outcome),
            data,
            prev: head.hash.clone(),
            ..Default::default()
        };
        e.hash = hash_of(&e);
        let mut file = std::fs::OpenOptions::new()
            .create(true)
            .append(true)
            .open(&self.path)
            .with_context(|| format!("open {}", self.path.display()))?;
        writeln!(file, "{}", serde_json::to_string(&e)?)?;
        head.seq = e.seq;
        head.hash = e.hash.clone();
        Ok(e)
    }

    /// Events after `after` (an index), in order.
    pub fn since(&self, after: i64) -> Vec<Event> {
        let Ok(f) = std::fs::File::open(&self.path) else {
            return Vec::new();
        };
        std::io::BufReader::new(f)
            .lines()
            .map_while(Result::ok)
            .filter_map(|l| serde_json::from_str::<Event>(&l).ok())
            .filter(|e| e.seq > after)
            .collect()
    }

    pub fn head_seq(&self) -> i64 {
        self.head.lock().unwrap().seq
    }
}

/// belai's `audit.Verify`: the seq of the first broken event, or -1.
pub fn verify(events: &[Event]) -> i64 {
    let (mut prev, mut want) = (String::new(), 0i64);
    for e in events {
        if e.seq != want || e.prev != prev || hash_of(e) != e.hash {
            return e.seq;
        }
        prev = e.hash.clone();
        want = e.seq + 1;
    }
    -1
}

#[cfg(test)]
mod tests {
    use super::*;

    // The cross-repo golden vector (belai internal/audit/audit_test.go).
    #[test]
    fn canonical_golden() {
        let e = Event {
            seq: 3,
            at: 1_790_000_000_000,
            scope: "agent".into(),
            kind: "repo.commit".into(),
            hostname: "build-01".into(),
            actor_kind: "agent".into(),
            actor: "delivery".into(),
            crew: "belai:delivery".into(),
            session_id: "22222222-2222-4222-8222-222222222222".into(),
            item_id: "K-a1b2c3".into(),
            repo: "belai".into(),
            branch: "belai/K-a1b2c3/a1".into(),
            commit: "0123456789abcdef0123456789abcdef01234567".into(),
            base_commit: "89abcdef0123456789abcdef0123456789abcdef".into(),
            vuln_id: "CVE-2026-12345".into(),
            outcome: "committed".into(),
            data: [
                ("files".to_string(), "3".to_string()),
                ("suite".to_string(), "go".to_string()),
            ]
            .into(),
            prev: "ab".repeat(32),
            ..Default::default()
        };
        let want = "belai-audit-v1\nprev=abababababababababababababababababababababababababababababababab\nseq=3\nat=1790000000000\n\
scope=agent\nkind=repo.commit\nhostname=build-01\nactorKind=agent\nactor=delivery\ncrew=belai:delivery\n\
sessionId=22222222-2222-4222-8222-222222222222\nitemId=K-a1b2c3\nrepo=belai\nbranch=belai/K-a1b2c3/a1\n\
commit=0123456789abcdef0123456789abcdef01234567\nbaseCommit=89abcdef0123456789abcdef0123456789abcdef\n\
vulnId=CVE-2026-12345\nseenRef=\nverdict=\noutcome=committed\nd.files=3\nd.suite=go\n";
        assert_eq!(canonical(&e), want);
        assert_eq!(
            hash_of(&e),
            "711f47bc6466431ccfd037fb315b9d7da2073e06dea738b297676e6a0ea6c336"
        );
    }

    #[test]
    fn the_chain_links_survives_reopen_and_refuses_unknown_keys() {
        let dir = tempfile::tempdir().unwrap();
        let p = dir.path().join("audit/stream.jsonl");
        let c = Chain::open(&p, "gpu box").unwrap();
        c.record(Fact::new("broker.started").with("version", "0.1.0"))
            .unwrap();
        c.record(
            Fact::new("broker.server_ready")
                .with("provider", "gemma")
                .with("runtime", "llama-server"),
        )
        .unwrap();
        assert!(
            c.record(Fact::new("broker.started").with("prompt", "x"))
                .is_err()
        );
        drop(c);
        let c = Chain::open(&p, "gpu box").unwrap();
        let e = c
            .record(Fact::new("broker.server_crashed").with("class", "oom; rm -rf"))
            .unwrap();
        assert_eq!(e.seq, 2);
        assert_eq!(e.hostname, "gpu-box");
        assert_eq!(e.data["class"], "oom--rm--rf");
        let all = c.since(-1);
        assert_eq!(all.len(), 3);
        assert_eq!(verify(&all), -1);
        let mut bad = all.clone();
        bad[1].outcome = "edited".into();
        assert_eq!(verify(&bad), 1);
        assert_eq!(c.since(1).len(), 1);
    }
}
