//! Broker log lines: stored scrubbed, matched against a closed rule table,
//! and usage lines folded into `llm_usage` and `usage_rows`.
//!
//! Raw text never enters the audit ledger. A rule that matches turns a line
//! into a fact with a fixed kind and identifier-shaped fields (a class, a
//! number), the way `fold_line` treats a belai host's audit stream.

use std::collections::BTreeMap;
use std::sync::LazyLock;

use anyhow::Result;
use regex::Regex;
use serde::Deserialize;
use serde_json::json;

use crate::Core;

/// One line as the broker sent it.
#[derive(Clone, Debug, Default, PartialEq)]
pub struct LineIn {
    pub source: String,
    pub seq: u64,
    pub at_ms: i64,
    pub level: String,
    pub text: String,
}

pub const MAX_LINE: usize = 4096;
pub const MAX_BATCH: usize = 1000;

/// What a rule makes of a line.
#[derive(Clone, Debug, PartialEq)]
pub enum Fact {
    /// An audit fact: a fixed kind and a class word.
    Audit {
        kind: &'static str,
        class: &'static str,
    },
    /// A number for the metrics view.
    Metric { name: &'static str, value: f64 },
}

struct Rule {
    re: Regex,
    make: fn(&regex::Captures) -> Option<Fact>,
}

/// The closed table, over vLLM, llama-server and ollama output.
static RULES: LazyLock<Vec<Rule>> = LazyLock::new(|| {
    fn r(p: &str, make: fn(&regex::Captures) -> Option<Fact>) -> Rule {
        Rule {
            re: Regex::new(p).expect("rule"),
            make,
        }
    }
    fn num(c: &regex::Captures, i: usize) -> Option<f64> {
        c.get(i)?.as_str().parse().ok()
    }
    vec![
        r(
            r"(?i)(cuda out of memory|outofmemoryerror|failed to allocate|cannot allocate memory|no available memory for the cache blocks)",
            |_| {
                Some(Fact::Audit {
                    kind: "broker.server.oom",
                    class: "oom",
                })
            },
        ),
        r(
            r"(?i)(cuda error|hip error|ggml_vulkan: .*(error|lost)|vk::.*error|device lost)",
            |_| {
                Some(Fact::Audit {
                    kind: "broker.server.gpu_error",
                    class: "gpu",
                })
            },
        ),
        r(
            r"(?i)(unknown model architecture|unsupported model architecture)",
            |_| {
                Some(Fact::Audit {
                    kind: "broker.server.unsupported",
                    class: "upgrade",
                })
            },
        ),
        r(
            r"(?i)(error loading model|failed to load model|invalid magic)",
            |_| {
                Some(Fact::Audit {
                    kind: "broker.server.load_failed",
                    class: "corrupt",
                })
            },
        ),
        r(r"(?i)(address already in use|couldn't bind)", |_| {
            Some(Fact::Audit {
                kind: "broker.server.port_busy",
                class: "port",
            })
        }),
        // vLLM: "Avg prompt throughput: 12.3 tokens/s, Avg generation throughput: 45.6 tokens/s"
        r(r"Avg generation throughput: ([0-9.]+) tokens/s", |c| {
            Some(Fact::Metric {
                name: "gen_tok_s",
                value: num(c, 1)?,
            })
        }),
        // vLLM: "GPU KV cache usage: 3.4%"
        r(r"GPU KV cache usage: ([0-9.]+)%", |c| {
            Some(Fact::Metric {
                name: "kv_cache_pct",
                value: num(c, 1)?,
            })
        }),
        // vLLM: "# GPU blocks: 1234" / "GPU KV cache size: 123,456 tokens"
        r(r"GPU KV cache size: ([0-9,]+) tokens", |c| {
            Some(Fact::Metric {
                name: "kv_cache_tokens",
                value: c.get(1)?.as_str().replace(',', "").parse().ok()?,
            })
        }),
        // llama-server: "eval time = 1234.56 ms / 100 tokens ( 12.35 ms per token, 81.00 tokens per second)"
        r(r"^\s*eval time = .*?([0-9.]+) tokens per second", |c| {
            Some(Fact::Metric {
                name: "gen_tok_s",
                value: num(c, 1)?,
            })
        }),
        // llama-server: "prompt eval time = ... ( ..., 512.00 tokens per second)"
        r(r"prompt eval time = .*?([0-9.]+) tokens per second", |c| {
            Some(Fact::Metric {
                name: "prompt_tok_s",
                value: num(c, 1)?,
            })
        }),
        // llama-server: "llama_context: n_ctx = 131072"
        r(r"n_ctx(?:_per_seq)?\s*=\s*([0-9]+)", |c| {
            Some(Fact::Metric {
                name: "n_ctx",
                value: num(c, 1)?,
            })
        }),
        // Any runtime: model loaded.
        r(
            r"(?i)(server is listening on|application startup complete|model loaded|main: server is listening)",
            |_| {
                Some(Fact::Audit {
                    kind: "broker.server.loaded",
                    class: "ready",
                })
            },
        ),
    ]
});

/// The first rule that matches `text`.
pub fn classify(text: &str) -> Option<Fact> {
    RULES
        .iter()
        .find_map(|r| r.re.captures(text).and_then(|c| (r.make)(&c)))
}

/// Masks Hugging Face and bearer tokens on top of the host scrubber.
pub fn scrub(text: &str) -> String {
    static HF: LazyLock<Regex> = LazyLock::new(|| Regex::new(r"hf_[A-Za-z0-9]{20,}").unwrap());
    static BEARER: LazyLock<Regex> =
        LazyLock::new(|| Regex::new(r"(?i)(bearer\s+)[A-Za-z0-9._~+/=-]{12,}").unwrap());
    static SK: LazyLock<Regex> = LazyLock::new(|| Regex::new(r"\bsk-[A-Za-z0-9_-]{16,}").unwrap());
    let s = crate::hosts::scrub_line(text);
    let s = HF.replace_all(&s, "hf_[redacted]");
    let s = BEARER.replace_all(&s, "${1}[redacted]");
    let s = SK.replace_all(&s, "sk-[redacted]");
    let mut s = s.into_owned();
    if s.len() > MAX_LINE {
        let mut i = MAX_LINE;
        while !s.is_char_boundary(i) {
            i -= 1;
        }
        s.truncate(i);
    }
    s
}

fn clean_source(s: &str) -> Option<String> {
    let ok = !s.is_empty()
        && s.len() <= 80
        && s.chars()
            .all(|c| c.is_ascii_alphanumeric() || "-_:.".contains(c));
    ok.then(|| s.to_string())
}

/// The broker's `usage` line (kls-broker `usage::Usage`).
#[derive(Debug, Default, Deserialize)]
#[serde(default)]
struct UsageLine {
    req_id: String,
    provider_id: String,
    model: String,
    session_id: String,
    status: u16,
    prompt_tokens: u64,
    completion_tokens: u64,
    ttft_ms: u32,
    total_ms: u32,
    at_ms: i64,
}

fn ident(s: &str, n: usize) -> String {
    s.chars()
        .filter(|c| c.is_ascii_alphanumeric() || "-_./:@".contains(*c))
        .take(n)
        .collect()
}

impl Core {
    /// Stores a batch of a broker's lines and returns the highest stored
    /// seq per source (the ack the broker resumes from).
    pub async fn broker_logs_ingest(
        &self,
        node_id: &str,
        lines: Vec<LineIn>,
    ) -> Result<BTreeMap<String, i64>> {
        let mut rows = Vec::with_capacity(lines.len().min(MAX_BATCH));
        let mut usage = Vec::new();
        let mut facts: Vec<(String, u64, Fact)> = Vec::new();
        for l in lines.into_iter().take(MAX_BATCH) {
            let Some(source) = clean_source(&l.source) else {
                continue;
            };
            let text = scrub(&l.text);
            if source == "usage" {
                if let Ok(u) = serde_json::from_str::<UsageLine>(&text) {
                    usage.push(kls_store::llm::LlmUsage {
                        node_id: node_id.into(),
                        req_id: ident(&u.req_id, 64),
                        provider_id: ident(&u.provider_id, 64),
                        at: if u.at_ms > 0 { u.at_ms } else { l.at_ms },
                        model: ident(&u.model, 120),
                        session_id: ident(&u.session_id, 64),
                        prompt_tokens: u.prompt_tokens.min(i64::MAX as u64) as i64,
                        completion_tokens: u.completion_tokens.min(i64::MAX as u64) as i64,
                        cached_tokens: 0,
                        ttft_ms: u.ttft_ms as i64,
                        duration_ms: u.total_ms as i64,
                        status: u.status as i64,
                        via: "broker".into(),
                    });
                }
            } else if source.starts_with("server:")
                && let Some(f) = classify(&text)
            {
                facts.push((source.clone(), l.seq, f));
            }
            let level = match l.level.as_str() {
                "error" | "warn" | "info" | "debug" => l.level,
                _ => "info".into(),
            };
            rows.push(kls_store::llm::BrokerLogLine {
                node_id: node_id.into(),
                source,
                seq: l.seq.min(i64::MAX as u64) as i64,
                at: l.at_ms,
                level,
                text,
            });
        }
        let store = self.store();
        let heads = store.insert_broker_log_lines(node_id, &rows).await?;
        let fresh = store.insert_llm_usage(&usage).await?;
        for u in &fresh {
            store
                .upsert_usage(&kls_store::vault::UsageRow {
                    id: format!("broker:{}:{}", node_id, u.req_id),
                    at: u.at,
                    source: "broker".into(),
                    session_id: u.session_id.clone(),
                    node_id: node_id.into(),
                    provider: format!("local-{}", u.provider_id),
                    model: u.model.clone(),
                    agent: String::new(),
                    repo: String::new(),
                    input_tokens: u.prompt_tokens,
                    output_tokens: u.completion_tokens,
                    cost_usd: 0.0,
                })
                .await?;
        }
        for (source, seq, f) in facts {
            let provider = source.trim_start_matches("server:").to_string();
            match f {
                Fact::Audit { kind, class } => {
                    self.audit_record(kls_store::audit::LedgerDraft {
                        at: 0,
                        kind: "broker".into(),
                        actor: format!("broker:{node_id}"),
                        actor_kind: "host".into(),
                        msg: format!("{kind} {provider} on {node_id} class={class}"),
                        subject: json!({ "event": kind, "provider": provider, "node": node_id }),
                        payload: json!({ "class": class }),
                        origin: format!("host:{node_id}"),
                        node_id: node_id.into(),
                        session_id: String::new(),
                        // A replayed line is chained once.
                        ref_key: Some(format!("broker:{node_id}:{source}:{seq}")),
                    })
                    .await?;
                }
                Fact::Metric { name, value } => {
                    self.emit(
                        "broker.metric",
                        node_id,
                        &json!({ "provider": provider, "name": name, "value": value }),
                    )
                    .await
                    .ok();
                }
            }
        }
        Ok(heads)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn rules_turn_known_lines_into_facts() {
        assert_eq!(
            classify("torch.OutOfMemoryError: CUDA out of memory. Tried"),
            Some(Fact::Audit {
                kind: "broker.server.oom",
                class: "oom"
            })
        );
        assert_eq!(
            classify(
                "INFO 12-05 [loggers.py:123] Avg prompt throughput: 10.0 tokens/s, Avg generation throughput: 45.5 tokens/s, Running: 1 reqs"
            ),
            Some(Fact::Metric {
                name: "gen_tok_s",
                value: 45.5
            })
        );
        assert_eq!(
            classify(
                "       eval time =    1234.56 ms /   100 tokens (   12.35 ms per token,    81.00 tokens per second)"
            ),
            Some(Fact::Metric {
                name: "gen_tok_s",
                value: 81.0
            })
        );
        assert_eq!(
            classify("llama_context: n_ctx         = 131072"),
            Some(Fact::Metric {
                name: "n_ctx",
                value: 131072.0
            })
        );
        assert_eq!(
            classify("main: server is listening on http://127.0.0.1:8080"),
            Some(Fact::Audit {
                kind: "broker.server.loaded",
                class: "ready"
            })
        );
        assert_eq!(classify("an ordinary line"), None);
    }

    #[test]
    fn secrets_are_masked() {
        let s = scrub(
            "token hf_abcdefghijklmnopqrstuvwxyz used with Bearer sk-abcdefghijklmnopqrstu\x1b[31m",
        );
        assert!(!s.contains("hf_abcdefghij"), "{s}");
        assert!(!s.contains("sk-abcdefghij"), "{s}");
        assert!(!s.contains('\x1b'));
    }

    #[tokio::test]
    async fn lines_store_once_usage_rolls_up_and_facts_reach_the_ledger() {
        let dir = tempfile::tempdir().unwrap();
        let core = Core::open(dir.path(), None).await.unwrap();
        let usage = r#"{"req_id":"r1","provider_id":"gemma","model":"gemma-4-e2b","session_id":"s1","status":200,"prompt_tokens":10,"completion_tokens":5,"ttft_ms":80,"total_ms":400,"at_ms":1000}"#;
        let batch = vec![
            LineIn {
                source: "server:gemma".into(),
                seq: 1,
                at_ms: 1,
                level: "error".into(),
                text: "CUDA out of memory".into(),
            },
            LineIn {
                source: "usage".into(),
                seq: 2,
                at_ms: 2,
                level: "info".into(),
                text: usage.into(),
            },
            LineIn {
                source: "../etc".into(),
                seq: 3,
                at_ms: 3,
                level: "info".into(),
                text: "dropped".into(),
            },
        ];
        let heads = core.broker_logs_ingest("n1", batch.clone()).await.unwrap();
        assert_eq!(heads.get("server:gemma"), Some(&1));
        // A replay stores nothing twice and rolls up nothing twice.
        core.broker_logs_ingest("n1", batch).await.unwrap();
        let tail = core
            .store()
            .broker_log_tail("n1", "", "", 10)
            .await
            .unwrap();
        assert_eq!(tail.len(), 2);
        let u = core.store().llm_usage_since("n1", 0, 10).await.unwrap();
        assert_eq!(u.len(), 1);
        let q = kls_store::audit::LedgerQuery {
            kinds: vec!["broker".into()],
            ..Default::default()
        };
        assert_eq!(core.store().ledger_count(&q).await.unwrap(), 1);
    }
}
