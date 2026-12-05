//! Store: local model server brokers (docs/local-llm.md). Migration 0273.
//!
//! Model cards, launch profiles and providers are the owner's configuration;
//! broker status, metrics, log lines and usage are what brokers report. The
//! store keeps profile and card bodies as JSON and never interprets them:
//! `kls-llm-presets` validates a profile before it is saved.

use super::*;

/// A cached Hugging Face model card.
#[derive(Clone, Debug, Default, PartialEq)]
pub struct ModelCardRow {
    /// `repo@revision`.
    pub id: String,
    pub repo: String,
    pub revision: String,
    pub etag: String,
    pub meta_json: String,
    pub artifacts_json: String,
    pub readme: String,
    pub fetched_at: i64,
    pub node_id: String,
}

#[derive(Clone, Debug, Default, PartialEq)]
pub struct LaunchProfileRow {
    pub id: String,
    pub card_id: String,
    pub name: String,
    pub runtime: String,
    pub profile_json: String,
    pub preferred: bool,
    pub builtin: bool,
    pub verified_json: String,
    pub created_at: i64,
    pub updated_at: i64,
}

#[derive(Clone, Debug, Default, PartialEq)]
pub struct LlmProvider {
    pub id: String,
    pub name: String,
    pub node_id: String,
    pub card_id: String,
    pub profile_id: String,
    pub served_model_name: String,
    pub managed: bool,
    pub enabled: bool,
    pub dispatch_enabled: bool,
    /// "auto", "direct" or "relay".
    pub reach: String,
    pub base_url: String,
    pub port: i64,
    pub key_sha256: String,
    pub created_at: i64,
    pub updated_at: i64,
}

#[derive(Clone, Debug, Default, PartialEq)]
pub struct BrokerStatusRow {
    pub node_id: String,
    pub at: i64,
    pub status_json: String,
    pub caps_json: String,
    pub received_at: i64,
}

/// One minute of one server's figures.
#[derive(Clone, Debug, Default, PartialEq)]
pub struct BrokerMetric {
    pub node_id: String,
    pub provider_id: String,
    /// Start of the minute, Unix ms.
    pub at: i64,
    pub gpu_util: f64,
    pub vram_used: i64,
    pub in_flight: i64,
    pub queued: i64,
    pub tok_s: f64,
    pub ttft_p50_ms: i64,
    pub requests: i64,
    pub errors: i64,
}

#[derive(Clone, Debug, Default, PartialEq)]
pub struct BrokerLogLine {
    pub node_id: String,
    pub source: String,
    pub seq: i64,
    pub at: i64,
    pub level: String,
    pub text: String,
}

#[derive(Clone, Debug, Default, PartialEq)]
pub struct LlmUsage {
    pub node_id: String,
    pub req_id: String,
    pub provider_id: String,
    pub at: i64,
    pub model: String,
    pub session_id: String,
    pub prompt_tokens: i64,
    pub completion_tokens: i64,
    pub cached_tokens: i64,
    pub ttft_ms: i64,
    pub duration_ms: i64,
    pub status: i64,
    pub via: String,
}

const CARD_COLS: &str =
    "id, repo, revision, etag, meta_json, artifacts_json, readme, fetched_at, node_id";
const PROFILE_COLS: &str = "id, card_id, name, runtime, profile_json, preferred, builtin, verified_json, created_at, updated_at";
const PROVIDER_COLS: &str = "id, name, node_id, card_id, profile_id, served_model_name, managed, enabled, \
     dispatch_enabled, reach, base_url, port, key_sha256, created_at, updated_at";
const LOG_COLS: &str = "node_id, source, seq, at, level, text";
const METRIC_COLS: &str = "node_id, provider_id, at, gpu_util, vram_used, in_flight, queued, tok_s, \
     ttft_p50_ms, requests, errors";
const USAGE_COLS: &str = "node_id, req_id, provider_id, at, model, session_id, prompt_tokens, \
     completion_tokens, cached_tokens, ttft_ms, duration_ms, status, via";

fn card_row(r: &AnyRow) -> Result<ModelCardRow> {
    Ok(ModelCardRow {
        id: r.try_get("id")?,
        repo: r.try_get("repo")?,
        revision: r.try_get("revision")?,
        etag: r.try_get("etag")?,
        meta_json: r.try_get("meta_json")?,
        artifacts_json: r.try_get("artifacts_json")?,
        readme: r.try_get("readme")?,
        fetched_at: r.try_get("fetched_at")?,
        node_id: r.try_get("node_id")?,
    })
}

fn profile_row(r: &AnyRow) -> Result<LaunchProfileRow> {
    Ok(LaunchProfileRow {
        id: r.try_get("id")?,
        card_id: r.try_get("card_id")?,
        name: r.try_get("name")?,
        runtime: r.try_get("runtime")?,
        profile_json: r.try_get("profile_json")?,
        preferred: r.try_get::<i64, _>("preferred")? != 0,
        builtin: r.try_get::<i64, _>("builtin")? != 0,
        verified_json: r.try_get("verified_json")?,
        created_at: r.try_get("created_at")?,
        updated_at: r.try_get("updated_at")?,
    })
}

fn provider_row(r: &AnyRow) -> Result<LlmProvider> {
    Ok(LlmProvider {
        id: r.try_get("id")?,
        name: r.try_get("name")?,
        node_id: r.try_get("node_id")?,
        card_id: r.try_get("card_id")?,
        profile_id: r.try_get("profile_id")?,
        served_model_name: r.try_get("served_model_name")?,
        managed: r.try_get::<i64, _>("managed")? != 0,
        enabled: r.try_get::<i64, _>("enabled")? != 0,
        dispatch_enabled: r.try_get::<i64, _>("dispatch_enabled")? != 0,
        reach: r.try_get("reach")?,
        base_url: r.try_get("base_url")?,
        port: r.try_get("port")?,
        key_sha256: r.try_get("key_sha256")?,
        created_at: r.try_get("created_at")?,
        updated_at: r.try_get("updated_at")?,
    })
}

fn log_row(r: &AnyRow) -> Result<BrokerLogLine> {
    Ok(BrokerLogLine {
        node_id: r.try_get("node_id")?,
        source: r.try_get("source")?,
        seq: r.try_get("seq")?,
        at: r.try_get("at")?,
        level: r.try_get("level")?,
        text: r.try_get("text")?,
    })
}

fn metric_row(r: &AnyRow) -> Result<BrokerMetric> {
    Ok(BrokerMetric {
        node_id: r.try_get("node_id")?,
        provider_id: r.try_get("provider_id")?,
        at: r.try_get("at")?,
        gpu_util: r.try_get("gpu_util")?,
        vram_used: r.try_get("vram_used")?,
        in_flight: r.try_get("in_flight")?,
        queued: r.try_get("queued")?,
        tok_s: r.try_get("tok_s")?,
        ttft_p50_ms: r.try_get("ttft_p50_ms")?,
        requests: r.try_get("requests")?,
        errors: r.try_get("errors")?,
    })
}

fn usage_row(r: &AnyRow) -> Result<LlmUsage> {
    Ok(LlmUsage {
        node_id: r.try_get("node_id")?,
        req_id: r.try_get("req_id")?,
        provider_id: r.try_get("provider_id")?,
        at: r.try_get("at")?,
        model: r.try_get("model")?,
        session_id: r.try_get("session_id")?,
        prompt_tokens: r.try_get("prompt_tokens")?,
        completion_tokens: r.try_get("completion_tokens")?,
        cached_tokens: r.try_get("cached_tokens")?,
        ttft_ms: r.try_get("ttft_ms")?,
        duration_ms: r.try_get("duration_ms")?,
        status: r.try_get("status")?,
        via: r.try_get("via")?,
    })
}

impl Store {
    // ---- model cards -------------------------------------------------------

    pub async fn upsert_model_card(&self, c: &ModelCardRow) -> Result<()> {
        sqlx::query(self.sql(
            "INSERT INTO llm_model_cards (id, repo, revision, etag, meta_json, artifacts_json, readme, fetched_at, node_id) \
             VALUES (?, ?, ?, ?, ?, ?, ?, ?, ?) ON CONFLICT (id) DO UPDATE SET etag = excluded.etag, \
             meta_json = excluded.meta_json, artifacts_json = excluded.artifacts_json, readme = excluded.readme, \
             fetched_at = excluded.fetched_at, node_id = excluded.node_id",
        ))
        .bind(&c.id)
        .bind(&c.repo)
        .bind(&c.revision)
        .bind(&c.etag)
        .bind(&c.meta_json)
        .bind(&c.artifacts_json)
        .bind(&c.readme)
        .bind(c.fetched_at)
        .bind(&c.node_id)
        .execute(&self.pool)
        .await?;
        Ok(())
    }

    pub async fn model_card(&self, id: &str) -> Result<Option<ModelCardRow>> {
        let q = format!("SELECT {CARD_COLS} FROM llm_model_cards WHERE id = ?");
        let row = sqlx::query(self.sql(&q))
            .bind(id)
            .fetch_optional(&self.pool)
            .await?;
        row.as_ref().map(card_row).transpose()
    }

    /// The newest card fetched for a repository, any revision.
    pub async fn model_card_by_repo(&self, repo: &str) -> Result<Option<ModelCardRow>> {
        let q = format!(
            "SELECT {CARD_COLS} FROM llm_model_cards WHERE repo = ? ORDER BY fetched_at DESC LIMIT 1"
        );
        let row = sqlx::query(self.sql(&q))
            .bind(repo)
            .fetch_optional(&self.pool)
            .await?;
        row.as_ref().map(card_row).transpose()
    }

    pub async fn model_cards(&self) -> Result<Vec<ModelCardRow>> {
        let q = format!("SELECT {CARD_COLS} FROM llm_model_cards ORDER BY repo, fetched_at DESC");
        let rows = sqlx::query(self.sql(&q)).fetch_all(&self.pool).await?;
        rows.iter().map(card_row).collect()
    }

    // ---- launch profiles ---------------------------------------------------

    pub async fn upsert_launch_profile(&self, p: &LaunchProfileRow) -> Result<()> {
        let now = now_ms();
        sqlx::query(self.sql(
            "INSERT INTO llm_launch_profiles (id, card_id, name, runtime, profile_json, preferred, builtin, \
             verified_json, created_at, updated_at) VALUES (?, ?, ?, ?, ?, ?, ?, ?, ?, ?) \
             ON CONFLICT (id) DO UPDATE SET card_id = excluded.card_id, name = excluded.name, \
             runtime = excluded.runtime, profile_json = excluded.profile_json, preferred = excluded.preferred, \
             builtin = excluded.builtin, updated_at = excluded.updated_at",
        ))
        .bind(&p.id)
        .bind(&p.card_id)
        .bind(&p.name)
        .bind(&p.runtime)
        .bind(&p.profile_json)
        .bind(i64::from(p.preferred))
        .bind(i64::from(p.builtin))
        .bind(if p.verified_json.is_empty() { "{}" } else { &p.verified_json })
        .bind(if p.created_at > 0 { p.created_at } else { now })
        .bind(now)
        .execute(&self.pool)
        .await?;
        Ok(())
    }

    pub async fn launch_profile(&self, id: &str) -> Result<Option<LaunchProfileRow>> {
        let q = format!("SELECT {PROFILE_COLS} FROM llm_launch_profiles WHERE id = ?");
        let row = sqlx::query(self.sql(&q))
            .bind(id)
            .fetch_optional(&self.pool)
            .await?;
        row.as_ref().map(profile_row).transpose()
    }

    /// Every profile, or only those for `card_id` when it is not empty;
    /// preferred first.
    pub async fn launch_profiles(&self, card_id: &str) -> Result<Vec<LaunchProfileRow>> {
        let rows = if card_id.is_empty() {
            let q = format!(
                "SELECT {PROFILE_COLS} FROM llm_launch_profiles ORDER BY card_id, preferred DESC, name"
            );
            sqlx::query(self.sql(&q)).fetch_all(&self.pool).await?
        } else {
            let q = format!(
                "SELECT {PROFILE_COLS} FROM llm_launch_profiles WHERE card_id = ? ORDER BY preferred DESC, name"
            );
            sqlx::query(self.sql(&q))
                .bind(card_id)
                .fetch_all(&self.pool)
                .await?
        };
        rows.iter().map(profile_row).collect()
    }

    pub async fn delete_launch_profile(&self, id: &str) -> Result<bool> {
        let res =
            sqlx::query(self.sql("DELETE FROM llm_launch_profiles WHERE id = ? AND builtin = 0"))
                .bind(id)
                .execute(&self.pool)
                .await?;
        Ok(res.rows_affected() == 1)
    }

    /// Records a passing readiness test of a profile on a broker.
    pub async fn mark_profile_verified(&self, id: &str, node_id: &str, at: i64) -> Result<()> {
        let Some(p) = self.launch_profile(id).await? else {
            bail!("no launch profile {id}");
        };
        let mut v: serde_json::Map<String, serde_json::Value> =
            serde_json::from_str(&p.verified_json).unwrap_or_default();
        v.insert(node_id.to_string(), serde_json::Value::from(at));
        sqlx::query(self.sql("UPDATE llm_launch_profiles SET verified_json = ? WHERE id = ?"))
            .bind(serde_json::Value::Object(v).to_string())
            .bind(id)
            .execute(&self.pool)
            .await?;
        Ok(())
    }

    // ---- providers ---------------------------------------------------------

    pub async fn upsert_llm_provider(&self, p: &LlmProvider) -> Result<()> {
        if !matches!(p.reach.as_str(), "auto" | "direct" | "relay") {
            bail!("reach must be auto, direct or relay");
        }
        let now = now_ms();
        sqlx::query(self.sql(
            "INSERT INTO llm_providers (id, name, node_id, card_id, profile_id, served_model_name, managed, \
             enabled, dispatch_enabled, reach, base_url, port, key_sha256, created_at, updated_at) \
             VALUES (?, ?, ?, ?, ?, ?, ?, ?, ?, ?, ?, ?, ?, ?, ?) ON CONFLICT (id) DO UPDATE SET \
             name = excluded.name, node_id = excluded.node_id, card_id = excluded.card_id, \
             profile_id = excluded.profile_id, served_model_name = excluded.served_model_name, \
             managed = excluded.managed, enabled = excluded.enabled, dispatch_enabled = excluded.dispatch_enabled, \
             reach = excluded.reach, base_url = excluded.base_url, port = excluded.port, \
             key_sha256 = excluded.key_sha256, updated_at = excluded.updated_at",
        ))
        .bind(&p.id)
        .bind(&p.name)
        .bind(&p.node_id)
        .bind(&p.card_id)
        .bind(&p.profile_id)
        .bind(&p.served_model_name)
        .bind(i64::from(p.managed))
        .bind(i64::from(p.enabled))
        .bind(i64::from(p.dispatch_enabled))
        .bind(&p.reach)
        .bind(&p.base_url)
        .bind(p.port)
        .bind(&p.key_sha256)
        .bind(if p.created_at > 0 { p.created_at } else { now })
        .bind(now)
        .execute(&self.pool)
        .await?;
        Ok(())
    }

    pub async fn llm_provider(&self, id: &str) -> Result<Option<LlmProvider>> {
        let q = format!("SELECT {PROVIDER_COLS} FROM llm_providers WHERE id = ?");
        let row = sqlx::query(self.sql(&q))
            .bind(id)
            .fetch_optional(&self.pool)
            .await?;
        row.as_ref().map(provider_row).transpose()
    }

    pub async fn llm_providers(&self) -> Result<Vec<LlmProvider>> {
        let q = format!("SELECT {PROVIDER_COLS} FROM llm_providers ORDER BY name");
        let rows = sqlx::query(self.sql(&q)).fetch_all(&self.pool).await?;
        rows.iter().map(provider_row).collect()
    }

    pub async fn delete_llm_provider(&self, id: &str) -> Result<bool> {
        let res = sqlx::query(self.sql("DELETE FROM llm_providers WHERE id = ?"))
            .bind(id)
            .execute(&self.pool)
            .await?;
        Ok(res.rows_affected() == 1)
    }

    /// Sets the provider's base URL and port from its broker's status.
    pub async fn set_llm_provider_endpoint(
        &self,
        id: &str,
        base_url: &str,
        port: i64,
    ) -> Result<()> {
        sqlx::query(self.sql(
            "UPDATE llm_providers SET base_url = ?, port = ? WHERE id = ? AND (base_url <> ? OR port <> ?)",
        ))
        .bind(base_url)
        .bind(port)
        .bind(id)
        .bind(base_url)
        .bind(port)
        .execute(&self.pool)
        .await?;
        Ok(())
    }

    // ---- broker status -----------------------------------------------------

    pub async fn put_broker_status(&self, node_id: &str, at: i64, status_json: &str) -> Result<()> {
        sqlx::query(self.sql(
            "INSERT INTO broker_status (node_id, at, status_json, received_at) VALUES (?, ?, ?, ?) \
             ON CONFLICT (node_id) DO UPDATE SET at = excluded.at, status_json = excluded.status_json, \
             received_at = excluded.received_at",
        ))
        .bind(node_id)
        .bind(at)
        .bind(status_json)
        .bind(now_ms())
        .execute(&self.pool)
        .await?;
        Ok(())
    }

    /// Stores the broker's capabilities (from its HostAdvert).
    pub async fn put_broker_caps(&self, node_id: &str, caps_json: &str) -> Result<()> {
        sqlx::query(self.sql(
            "INSERT INTO broker_status (node_id, at, status_json, caps_json, received_at) VALUES (?, 0, '{}', ?, ?) \
             ON CONFLICT (node_id) DO UPDATE SET caps_json = excluded.caps_json",
        ))
        .bind(node_id)
        .bind(caps_json)
        .bind(now_ms())
        .execute(&self.pool)
        .await?;
        Ok(())
    }

    pub async fn broker_status(&self, node_id: &str) -> Result<Option<BrokerStatusRow>> {
        let row = sqlx::query(self.sql(
            "SELECT node_id, at, status_json, caps_json, received_at FROM broker_status WHERE node_id = ?",
        ))
        .bind(node_id)
        .fetch_optional(&self.pool)
        .await?;
        row.map(|r| {
            Ok(BrokerStatusRow {
                node_id: r.try_get("node_id")?,
                at: r.try_get("at")?,
                status_json: r.try_get("status_json")?,
                caps_json: r.try_get("caps_json")?,
                received_at: r.try_get("received_at")?,
            })
        })
        .transpose()
    }

    pub async fn broker_statuses(&self) -> Result<Vec<BrokerStatusRow>> {
        let rows = sqlx::query(self.sql(
            "SELECT node_id, at, status_json, caps_json, received_at FROM broker_status ORDER BY node_id",
        ))
        .fetch_all(&self.pool)
        .await?;
        rows.iter()
            .map(|r| {
                Ok(BrokerStatusRow {
                    node_id: r.try_get("node_id")?,
                    at: r.try_get("at")?,
                    status_json: r.try_get("status_json")?,
                    caps_json: r.try_get("caps_json")?,
                    received_at: r.try_get("received_at")?,
                })
            })
            .collect()
    }

    // ---- metrics -----------------------------------------------------------

    /// Writes one minute's sample; a later sample in the same minute
    /// replaces gauges and keeps the highest counters.
    pub async fn put_broker_metric(&self, m: &BrokerMetric) -> Result<()> {
        sqlx::query(self.sql(
            "INSERT INTO broker_metrics (node_id, provider_id, at, gpu_util, vram_used, in_flight, queued, tok_s, \
             ttft_p50_ms, requests, errors) VALUES (?, ?, ?, ?, ?, ?, ?, ?, ?, ?, ?) \
             ON CONFLICT (node_id, provider_id, at) DO UPDATE SET gpu_util = excluded.gpu_util, \
             vram_used = excluded.vram_used, in_flight = excluded.in_flight, queued = excluded.queued, \
             tok_s = excluded.tok_s, ttft_p50_ms = excluded.ttft_p50_ms, \
             requests = CASE WHEN excluded.requests > broker_metrics.requests THEN excluded.requests ELSE broker_metrics.requests END, \
             errors = CASE WHEN excluded.errors > broker_metrics.errors THEN excluded.errors ELSE broker_metrics.errors END",
        ))
        .bind(&m.node_id)
        .bind(&m.provider_id)
        .bind(m.at - m.at.rem_euclid(60_000))
        .bind(m.gpu_util)
        .bind(m.vram_used)
        .bind(m.in_flight)
        .bind(m.queued)
        .bind(m.tok_s)
        .bind(m.ttft_p50_ms)
        .bind(m.requests)
        .bind(m.errors)
        .execute(&self.pool)
        .await?;
        Ok(())
    }

    pub async fn broker_metrics(
        &self,
        node_id: &str,
        provider_id: &str,
        since: i64,
    ) -> Result<Vec<BrokerMetric>> {
        let q = format!(
            "SELECT {METRIC_COLS} FROM broker_metrics WHERE node_id = ? AND (? = '' OR provider_id = ?) AND at >= ? \
             ORDER BY at"
        );
        let rows = sqlx::query(self.sql(&q))
            .bind(node_id)
            .bind(provider_id)
            .bind(provider_id)
            .bind(since)
            .fetch_all(&self.pool)
            .await?;
        rows.iter().map(metric_row).collect()
    }

    pub async fn prune_broker_metrics(&self, before: i64) -> Result<u64> {
        let res = sqlx::query(self.sql("DELETE FROM broker_metrics WHERE at < ?"))
            .bind(before)
            .execute(&self.pool)
            .await?;
        Ok(res.rows_affected())
    }

    // ---- log lines ---------------------------------------------------------

    /// Stores lines (already scrubbed), ignoring any seq already held, and
    /// returns the highest seq held per source among those touched.
    pub async fn insert_broker_log_lines(
        &self,
        node_id: &str,
        lines: &[BrokerLogLine],
    ) -> Result<std::collections::BTreeMap<String, i64>> {
        let mut tx = self.begin_write().await?;
        for l in lines {
            sqlx::query(self.sql(
                "INSERT INTO broker_log_lines (node_id, source, seq, at, level, text) VALUES (?, ?, ?, ?, ?, ?) \
                 ON CONFLICT (node_id, source, seq) DO NOTHING",
            ))
            .bind(node_id)
            .bind(&l.source)
            .bind(l.seq)
            .bind(l.at)
            .bind(&l.level)
            .bind(&l.text)
            .execute(&mut *tx)
            .await?;
        }
        tx.commit().await?;
        let mut out = std::collections::BTreeMap::new();
        for src in lines
            .iter()
            .map(|l| l.source.as_str())
            .collect::<std::collections::BTreeSet<_>>()
        {
            let max: Option<i64> = sqlx::query(self.sql(
                "SELECT MAX(seq) AS m FROM broker_log_lines WHERE node_id = ? AND source = ?",
            ))
            .bind(node_id)
            .bind(src)
            .fetch_one(&self.pool)
            .await?
            .try_get("m")?;
            out.insert(src.to_string(), max.unwrap_or(0));
        }
        Ok(out)
    }

    /// The highest stored seq for each source of a broker (resume points).
    pub async fn broker_log_heads(
        &self,
        node_id: &str,
    ) -> Result<std::collections::BTreeMap<String, i64>> {
        let rows = sqlx::query(self.sql(
            "SELECT source, MAX(seq) AS m FROM broker_log_lines WHERE node_id = ? GROUP BY source",
        ))
        .bind(node_id)
        .fetch_all(&self.pool)
        .await?;
        rows.iter()
            .map(|r| Ok((r.try_get::<String, _>("source")?, r.try_get::<i64, _>("m")?)))
            .collect()
    }

    /// The newest `limit` lines, oldest first, filtered by source prefix and
    /// a case-insensitive substring when they are not empty.
    pub async fn broker_log_tail(
        &self,
        node_id: &str,
        source_prefix: &str,
        contains: &str,
        limit: i64,
    ) -> Result<Vec<BrokerLogLine>> {
        let q = format!(
            "SELECT {LOG_COLS} FROM broker_log_lines WHERE node_id = ? AND source LIKE ? AND LOWER(text) LIKE ? ESCAPE '\\' \
             ORDER BY at DESC, seq DESC LIMIT ?"
        );
        let esc = |s: &str| {
            s.replace('\\', "\\\\")
                .replace('%', "\\%")
                .replace('_', "\\_")
        };
        let rows = sqlx::query(self.sql(&q))
            .bind(node_id)
            .bind(format!("{}%", source_prefix))
            .bind(format!("%{}%", esc(&contains.to_lowercase())))
            .bind(limit.clamp(1, 10_000))
            .fetch_all(&self.pool)
            .await?;
        let mut out: Vec<BrokerLogLine> = rows.iter().map(log_row).collect::<Result<_>>()?;
        out.reverse();
        Ok(out)
    }

    pub async fn prune_broker_logs(&self, before: i64) -> Result<u64> {
        let res = sqlx::query(self.sql("DELETE FROM broker_log_lines WHERE at < ?"))
            .bind(before)
            .execute(&self.pool)
            .await?;
        Ok(res.rows_affected())
    }

    // ---- usage -------------------------------------------------------------

    /// Stores usage rows; a request id already held is ignored. Returns the
    /// rows that were new.
    pub async fn insert_llm_usage(&self, rows: &[LlmUsage]) -> Result<Vec<LlmUsage>> {
        let mut fresh = Vec::new();
        let mut tx = self.begin_write().await?;
        for u in rows {
            let res = sqlx::query(self.sql(
                "INSERT INTO llm_usage (node_id, req_id, provider_id, at, model, session_id, prompt_tokens, \
                 completion_tokens, cached_tokens, ttft_ms, duration_ms, status, via) \
                 VALUES (?, ?, ?, ?, ?, ?, ?, ?, ?, ?, ?, ?, ?) ON CONFLICT (node_id, req_id) DO NOTHING",
            ))
            .bind(&u.node_id)
            .bind(&u.req_id)
            .bind(&u.provider_id)
            .bind(u.at)
            .bind(&u.model)
            .bind(&u.session_id)
            .bind(u.prompt_tokens)
            .bind(u.completion_tokens)
            .bind(u.cached_tokens)
            .bind(u.ttft_ms)
            .bind(u.duration_ms)
            .bind(u.status)
            .bind(&u.via)
            .execute(&mut *tx)
            .await?;
            if res.rows_affected() == 1 {
                fresh.push(u.clone());
            }
        }
        tx.commit().await?;
        Ok(fresh)
    }

    pub async fn llm_usage_since(
        &self,
        node_id: &str,
        since: i64,
        limit: i64,
    ) -> Result<Vec<LlmUsage>> {
        let q = format!(
            "SELECT {USAGE_COLS} FROM llm_usage WHERE (? = '' OR node_id = ?) AND at >= ? ORDER BY at DESC LIMIT ?"
        );
        let rows = sqlx::query(self.sql(&q))
            .bind(node_id)
            .bind(node_id)
            .bind(since)
            .bind(limit.clamp(1, 10_000))
            .fetch_all(&self.pool)
            .await?;
        rows.iter().map(usage_row).collect()
    }

    pub async fn prune_llm_usage(&self, before: i64) -> Result<u64> {
        let res = sqlx::query(self.sql("DELETE FROM llm_usage WHERE at < ?"))
            .bind(before)
            .execute(&self.pool)
            .await?;
        Ok(res.rows_affected())
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_broker_takes_no_dispatch() {
        let mut c = crate::Capabilities::default();
        assert!(c.takes_dispatch("session"), "an older host takes sessions");
        c.broker = true;
        for k in ["session", "worker", "crew", "library_install"] {
            assert!(!c.takes_dispatch(k), "{k}");
        }
    }

    async fn stores() -> Vec<(Store, Option<tempfile::TempDir>)> {
        let dir = tempfile::tempdir().unwrap();
        let mut out = vec![(
            Store::open_sqlite(&dir.path().join("t.db")).await.unwrap(),
            Some(dir),
        )];
        if let Ok(url) = std::env::var("KLS_TEST_POSTGRES_URL") {
            let s = Store::open(&url).await.unwrap();
            for t in [
                "llm_model_cards",
                "llm_launch_profiles",
                "llm_providers",
                "broker_status",
                "broker_metrics",
                "broker_log_lines",
                "llm_usage",
            ] {
                sqlx::query(AssertSqlSafe(format!("DELETE FROM {t}")))
                    .execute(&s.pool)
                    .await
                    .unwrap();
            }
            out.push((s, None));
        }
        out
    }

    #[tokio::test]
    async fn broker_tokens_make_broker_nodes() {
        for (s, _d) in stores().await {
            let id = format!("t{}-{}", now_ms(), line!());
            s.insert_join_token_kind(&id, "h", "gpu box", now_ms() + 60_000, "broker")
                .await
                .unwrap();
            assert!(
                s.insert_join_token_kind("x", "h", "", 0, "admin")
                    .await
                    .is_err()
            );
            let node = format!("t{}-{}", now_ms(), line!());
            let tok = s.redeem_join_token(&id, "h", &node).await.unwrap();
            assert_eq!(tok.kind, "broker");
            s.insert_node_kind(
                &node,
                "gpu box",
                &HostInfo::default(),
                "serial",
                &id,
                &tok.kind,
            )
            .await
            .unwrap();
            assert_eq!(s.node(&node).await.unwrap().unwrap().kind, "broker");
            let plain = format!("t{}-{}", now_ms(), line!());
            s.insert_node(&plain, "host", &HostInfo::default(), "serial2", &id)
                .await
                .unwrap();
            assert_eq!(s.node(&plain).await.unwrap().unwrap().kind, "node");
        }
    }

    #[tokio::test]
    async fn cards_profiles_and_providers_round_trip() {
        for (s, _d) in stores().await {
            let card = ModelCardRow {
                id: "google/gemma-4-E4B-it@abc".into(),
                repo: "google/gemma-4-E4B-it".into(),
                revision: "abc".into(),
                meta_json: r#"{"context_length":131072}"#.into(),
                fetched_at: 5,
                ..Default::default()
            };
            s.upsert_model_card(&card).await.unwrap();
            s.upsert_model_card(&ModelCardRow {
                etag: "e2".into(),
                fetched_at: 6,
                ..card.clone()
            })
            .await
            .unwrap();
            assert_eq!(
                s.model_card_by_repo("google/gemma-4-E4B-it")
                    .await
                    .unwrap()
                    .unwrap()
                    .etag,
                "e2"
            );

            let p = LaunchProfileRow {
                id: "gemma-4-e4b-llama-vulkan-q4km".into(),
                card_id: card.id.clone(),
                name: "llama".into(),
                runtime: "llama-server".into(),
                profile_json: "{}".into(),
                preferred: true,
                builtin: true,
                ..Default::default()
            };
            s.upsert_launch_profile(&p).await.unwrap();
            s.upsert_launch_profile(&LaunchProfileRow {
                id: "cpu".into(),
                preferred: false,
                builtin: false,
                ..p.clone()
            })
            .await
            .unwrap();
            let ps = s.launch_profiles(&card.id).await.unwrap();
            assert_eq!(ps.len(), 2);
            assert!(ps[0].preferred);
            assert!(
                !s.delete_launch_profile(&p.id).await.unwrap(),
                "built-in profiles stay"
            );
            assert!(s.delete_launch_profile("cpu").await.unwrap());
            s.mark_profile_verified(&p.id, "n1", 9).await.unwrap();
            assert_eq!(
                s.launch_profile(&p.id)
                    .await
                    .unwrap()
                    .unwrap()
                    .verified_json,
                r#"{"n1":9}"#
            );

            let prov = LlmProvider {
                id: "gemma".into(),
                name: "Gemma".into(),
                node_id: "n1".into(),
                card_id: card.id.clone(),
                profile_id: p.id.clone(),
                served_model_name: "gemma-4-e4b".into(),
                managed: true,
                reach: "auto".into(),
                ..Default::default()
            };
            s.upsert_llm_provider(&prov).await.unwrap();
            assert!(
                s.upsert_llm_provider(&LlmProvider {
                    reach: "x".into(),
                    ..prov.clone()
                })
                .await
                .is_err()
            );
            s.set_llm_provider_endpoint("gemma", "http://127.0.0.1:18090/v1", 18090)
                .await
                .unwrap();
            let got = s.llm_provider("gemma").await.unwrap().unwrap();
            assert_eq!(got.port, 18090);
            assert!(got.managed && !got.enabled);
            assert_eq!(s.llm_providers().await.unwrap().len(), 1);
            assert!(s.delete_llm_provider("gemma").await.unwrap());
        }
    }

    #[tokio::test]
    async fn logs_dedupe_by_seq_and_filter() {
        for (s, _d) in stores().await {
            let line = |src: &str, seq: i64, text: &str| BrokerLogLine {
                source: src.into(),
                seq,
                at: 1000 + seq,
                level: "info".into(),
                text: text.into(),
                ..Default::default()
            };
            let heads = s
                .insert_broker_log_lines(
                    "n1",
                    &[
                        line("broker", 1, "up"),
                        line("server:g", 1, "LOADING 50%"),
                        line("server:g", 2, "model loaded"),
                    ],
                )
                .await
                .unwrap();
            assert_eq!(heads["server:g"], 2);
            let heads = s
                .insert_broker_log_lines(
                    "n1",
                    &[line("server:g", 2, "dup"), line("server:g", 3, "ok")],
                )
                .await
                .unwrap();
            assert_eq!(heads["server:g"], 3);
            assert_eq!(s.broker_log_heads("n1").await.unwrap()["broker"], 1);
            let tail = s.broker_log_tail("n1", "server:", "", 10).await.unwrap();
            assert_eq!(
                tail.iter().map(|l| l.text.as_str()).collect::<Vec<_>>(),
                ["LOADING 50%", "model loaded", "ok"]
            );
            let hit = s.broker_log_tail("n1", "", "loaded", 10).await.unwrap();
            assert_eq!(hit.len(), 1);
            assert_eq!(
                s.broker_log_tail("n1", "", "50%", 10).await.unwrap().len(),
                1
            );
            assert_eq!(s.broker_log_tail("n1", "", "_", 10).await.unwrap().len(), 0);
            assert_eq!(s.prune_broker_logs(1002).await.unwrap(), 2);
        }
    }

    #[tokio::test]
    async fn metrics_bucket_by_minute_and_usage_is_idempotent() {
        for (s, _d) in stores().await {
            let m = BrokerMetric {
                node_id: "n1".into(),
                provider_id: "g".into(),
                at: 120_500,
                tok_s: 30.0,
                requests: 5,
                ..Default::default()
            };
            s.put_broker_metric(&m).await.unwrap();
            s.put_broker_metric(&BrokerMetric {
                at: 150_000,
                tok_s: 40.0,
                requests: 3,
                ..m.clone()
            })
            .await
            .unwrap();
            let got = s.broker_metrics("n1", "", 0).await.unwrap();
            assert_eq!(got.len(), 1);
            assert_eq!(got[0].at, 120_000);
            assert_eq!(got[0].tok_s, 40.0);
            assert_eq!(got[0].requests, 5);

            let u = LlmUsage {
                node_id: "n1".into(),
                req_id: "r1".into(),
                provider_id: "g".into(),
                at: 7,
                prompt_tokens: 10,
                completion_tokens: 3,
                via: "direct".into(),
                ..Default::default()
            };
            assert_eq!(
                s.insert_llm_usage(&[u.clone(), u.clone()])
                    .await
                    .unwrap()
                    .len(),
                1
            );
            assert_eq!(
                s.insert_llm_usage(std::slice::from_ref(&u))
                    .await
                    .unwrap()
                    .len(),
                0
            );
            assert_eq!(s.llm_usage_since("", 0, 10).await.unwrap().len(), 1);
            s.put_broker_status("n1", 5, "{}").await.unwrap();
            s.put_broker_caps("n1", r#"{"sandbox":true}"#)
                .await
                .unwrap();
            let st = s.broker_status("n1").await.unwrap().unwrap();
            assert_eq!(st.at, 5);
            assert_eq!(st.caps_json, r#"{"sandbox":true}"#);
        }
    }
}
