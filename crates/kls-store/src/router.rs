//! Store: the routing queue (migration 0280). Route items and the capacity
//! reserved for them, provider credit, host signal samples and the task-kind
//! cache. kls-router decides; these are its rows.

use super::*;

#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct RouteItem {
    pub id: String,
    pub source: String,
    pub source_ref: String,
    pub event_json: String,
    pub request_json: String,
    pub task_kind: String,
    pub kind_source: String,
    pub priority: i64,
    pub state: String,
    pub decision_json: String,
    pub pinned_json: String,
    pub attempts: i64,
    pub not_before: i64,
    pub parked_at: i64,
    pub park_reason: String,
    pub claimed_by: String,
    pub claim_until: i64,
    pub created_at: i64,
    pub updated_at: i64,
}

#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct RouteReservation {
    pub item_id: String,
    pub node_id: String,
    pub provider: String,
    pub model: String,
    pub slots: i64,
    pub est_tokens: i64,
    pub est_usd: f64,
    pub expires_at: i64,
}

#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct ProviderCredit {
    pub provider: String,
    pub balance_usd: f64,
    pub source: String,
    pub as_of: i64,
    pub low_at: f64,
    pub exhausted_at: i64,
    pub note: String,
    pub updated_at: i64,
}

#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct HostSample {
    pub node_id: String,
    pub signal: String,
    pub tier: i64,
    pub bucket_ts: i64,
    pub min_v: f64,
    pub max_v: f64,
    pub sum_v: f64,
    pub last_v: f64,
    pub n: i64,
    pub source: String,
}

/// Changes to an item; `None` leaves a column as it is.
#[derive(Clone, Debug, Default)]
pub struct RouteItemUpdate {
    pub state: Option<String>,
    pub task_kind: Option<String>,
    pub kind_source: Option<String>,
    pub priority: Option<i64>,
    pub decision_json: Option<String>,
    pub pinned_json: Option<String>,
    pub request_json: Option<String>,
    pub attempts: Option<i64>,
    pub not_before: Option<i64>,
    pub parked_at: Option<i64>,
    pub park_reason: Option<String>,
    /// Drops the claim.
    pub release: bool,
}

const ITEM_COLS: &str = "id, source, source_ref, event_json, request_json, task_kind, kind_source, \
     priority, state, decision_json, pinned_json, attempts, not_before, parked_at, park_reason, \
     claimed_by, claim_until, created_at, updated_at";

const SAMPLE_COLS: &str =
    "node_id, signal, tier, bucket_ts, min_v, max_v, sum_v, last_v, n, source";

fn item_row(r: &AnyRow) -> Result<RouteItem> {
    Ok(RouteItem {
        id: r.try_get("id")?,
        source: r.try_get("source")?,
        source_ref: r.try_get("source_ref")?,
        event_json: r.try_get("event_json")?,
        request_json: r.try_get("request_json")?,
        task_kind: r.try_get("task_kind")?,
        kind_source: r.try_get("kind_source")?,
        priority: r.try_get("priority")?,
        state: r.try_get("state")?,
        decision_json: r.try_get("decision_json")?,
        pinned_json: r.try_get("pinned_json")?,
        attempts: r.try_get("attempts")?,
        not_before: r.try_get("not_before")?,
        parked_at: r.try_get("parked_at")?,
        park_reason: r.try_get("park_reason")?,
        claimed_by: r.try_get("claimed_by")?,
        claim_until: r.try_get("claim_until")?,
        created_at: r.try_get("created_at")?,
        updated_at: r.try_get("updated_at")?,
    })
}

fn sample_row(r: &AnyRow) -> Result<HostSample> {
    Ok(HostSample {
        node_id: r.try_get("node_id")?,
        signal: r.try_get("signal")?,
        tier: r.try_get("tier")?,
        bucket_ts: r.try_get("bucket_ts")?,
        min_v: r.try_get("min_v")?,
        max_v: r.try_get("max_v")?,
        sum_v: r.try_get("sum_v")?,
        last_v: r.try_get("last_v")?,
        n: r.try_get("n")?,
        source: r.try_get("source")?,
    })
}

fn credit_row(r: &AnyRow) -> Result<ProviderCredit> {
    Ok(ProviderCredit {
        provider: r.try_get("provider")?,
        balance_usd: r.try_get("balance_usd")?,
        source: r.try_get("source")?,
        as_of: r.try_get("as_of")?,
        low_at: r.try_get("low_at")?,
        exhausted_at: r.try_get("exhausted_at")?,
        note: r.try_get("note")?,
        updated_at: r.try_get("updated_at")?,
    })
}

/// Item states a router still acts on.
pub const ROUTE_OPEN: &[&str] = &["queued", "parked", "routed"];

impl Store {
    // ---- items ---------------------------------------------------------------

    pub async fn route_insert(&self, i: &RouteItem) -> Result<()> {
        let q = format!(
            "INSERT INTO route_items ({ITEM_COLS}) VALUES (?, ?, ?, ?, ?, ?, ?, ?, ?, ?, ?, ?, ?, ?, ?, ?, ?, ?, ?)"
        );
        sqlx::query(self.sql(&q))
            .bind(&i.id)
            .bind(&i.source)
            .bind(&i.source_ref)
            .bind(&i.event_json)
            .bind(&i.request_json)
            .bind(&i.task_kind)
            .bind(&i.kind_source)
            .bind(i.priority)
            .bind(&i.state)
            .bind(&i.decision_json)
            .bind(&i.pinned_json)
            .bind(i.attempts)
            .bind(i.not_before)
            .bind(i.parked_at)
            .bind(&i.park_reason)
            .bind(&i.claimed_by)
            .bind(i.claim_until)
            .bind(i.created_at)
            .bind(i.updated_at)
            .execute(&self.pool)
            .await?;
        Ok(())
    }

    pub async fn route_item(&self, id: &str) -> Result<Option<RouteItem>> {
        let q = format!("SELECT {ITEM_COLS} FROM route_items WHERE id = ?");
        let row = sqlx::query(self.sql(&q))
            .bind(id)
            .fetch_optional(&self.pool)
            .await?;
        row.as_ref().map(item_row).transpose()
    }

    /// The newest item for a source reference (a workflow step's item).
    pub async fn route_item_for(
        &self,
        source: &str,
        source_ref: &str,
    ) -> Result<Option<RouteItem>> {
        let q = format!(
            "SELECT {ITEM_COLS} FROM route_items WHERE source = ? AND source_ref = ? \
             ORDER BY created_at DESC, id DESC LIMIT 1"
        );
        let row = sqlx::query(self.sql(&q))
            .bind(source)
            .bind(source_ref)
            .fetch_optional(&self.pool)
            .await?;
        row.as_ref().map(item_row).transpose()
    }

    /// Items in `states` (all when empty), newest first.
    pub async fn route_items(&self, states: &[&str], limit: i64) -> Result<Vec<RouteItem>> {
        let filter = if states.is_empty() {
            String::new()
        } else {
            format!(
                "WHERE state IN ({})",
                states.iter().map(|_| "?").collect::<Vec<_>>().join(", ")
            )
        };
        let q = format!(
            "SELECT {ITEM_COLS} FROM route_items {filter} ORDER BY created_at DESC, id DESC LIMIT ?"
        );
        let mut query = sqlx::query(self.sql(&q));
        for s in states {
            query = query.bind(*s);
        }
        let rows = query
            .bind(limit.clamp(1, 5000))
            .fetch_all(&self.pool)
            .await?;
        rows.iter().map(item_row).collect()
    }

    /// Items due for routing: queued or parked, past `not_before`, not
    /// claimed (or the claim lapsed).
    pub async fn route_due(&self, now: i64, limit: i64) -> Result<Vec<RouteItem>> {
        let q = format!(
            "SELECT {ITEM_COLS} FROM route_items WHERE state IN ('queued', 'parked') \
             AND not_before <= ? AND claim_until <= ? ORDER BY priority, created_at LIMIT ?"
        );
        let rows = sqlx::query(self.sql(&q))
            .bind(now)
            .bind(now)
            .bind(limit.clamp(1, 1000))
            .fetch_all(&self.pool)
            .await?;
        rows.iter().map(item_row).collect()
    }

    /// Takes an item for `who` until `until`, when it is in one of
    /// `states` and nobody else holds it. True when this caller won.
    pub async fn route_claim(
        &self,
        id: &str,
        who: &str,
        until: i64,
        states: &[&str],
    ) -> Result<bool> {
        let now = now_ms();
        let q = format!(
            "UPDATE route_items SET claimed_by = ?, claim_until = ?, updated_at = ? \
             WHERE id = ? AND claim_until <= ? AND state IN ({})",
            states.iter().map(|_| "?").collect::<Vec<_>>().join(", ")
        );
        let mut query = sqlx::query(self.sql(&q))
            .bind(who)
            .bind(until)
            .bind(now)
            .bind(id)
            .bind(now);
        for s in states {
            query = query.bind(*s);
        }
        Ok(query.execute(&self.pool).await?.rows_affected() == 1)
    }

    pub async fn route_update(&self, id: &str, u: &RouteItemUpdate) -> Result<()> {
        let mut set: Vec<&str> = vec!["updated_at = ?"];
        if u.state.is_some() {
            set.push("state = ?");
        }
        if u.task_kind.is_some() {
            set.push("task_kind = ?");
        }
        if u.kind_source.is_some() {
            set.push("kind_source = ?");
        }
        if u.priority.is_some() {
            set.push("priority = ?");
        }
        if u.decision_json.is_some() {
            set.push("decision_json = ?");
        }
        if u.pinned_json.is_some() {
            set.push("pinned_json = ?");
        }
        if u.request_json.is_some() {
            set.push("request_json = ?");
        }
        if u.attempts.is_some() {
            set.push("attempts = ?");
        }
        if u.not_before.is_some() {
            set.push("not_before = ?");
        }
        if u.parked_at.is_some() {
            set.push("parked_at = ?");
        }
        if u.park_reason.is_some() {
            set.push("park_reason = ?");
        }
        if u.release {
            set.push("claimed_by = ''");
            set.push("claim_until = 0");
        }
        let q = format!("UPDATE route_items SET {} WHERE id = ?", set.join(", "));
        let mut query = sqlx::query(self.sql(&q)).bind(now_ms());
        if let Some(v) = &u.state {
            query = query.bind(v);
        }
        if let Some(v) = &u.task_kind {
            query = query.bind(v);
        }
        if let Some(v) = &u.kind_source {
            query = query.bind(v);
        }
        if let Some(v) = u.priority {
            query = query.bind(v);
        }
        if let Some(v) = &u.decision_json {
            query = query.bind(v);
        }
        if let Some(v) = &u.pinned_json {
            query = query.bind(v);
        }
        if let Some(v) = &u.request_json {
            query = query.bind(v);
        }
        if let Some(v) = u.attempts {
            query = query.bind(v);
        }
        if let Some(v) = u.not_before {
            query = query.bind(v);
        }
        if let Some(v) = u.parked_at {
            query = query.bind(v);
        }
        if let Some(v) = &u.park_reason {
            query = query.bind(v);
        }
        query.bind(id).execute(&self.pool).await?;
        Ok(())
    }

    /// Counts by state (open states only), for the cockpit.
    pub async fn route_counts(&self) -> Result<Vec<(String, i64)>> {
        let rows = sqlx::query(self.sql(
            "SELECT state, COUNT(*) AS n FROM route_items WHERE state IN ('queued', 'parked', 'routed') GROUP BY state",
        ))
        .fetch_all(&self.pool)
        .await?;
        rows.iter()
            .map(|r| Ok((r.try_get("state")?, r.try_get("n")?)))
            .collect()
    }

    // ---- reservations --------------------------------------------------------

    pub async fn route_reserve(&self, r: &RouteReservation) -> Result<()> {
        sqlx::query(self.sql("DELETE FROM route_reservations WHERE item_id = ?"))
            .bind(&r.item_id)
            .execute(&self.pool)
            .await?;
        sqlx::query(self.sql(
            "INSERT INTO route_reservations (item_id, node_id, provider, model, slots, est_tokens, est_usd, expires_at) \
             VALUES (?, ?, ?, ?, ?, ?, ?, ?)",
        ))
        .bind(&r.item_id)
        .bind(&r.node_id)
        .bind(&r.provider)
        .bind(&r.model)
        .bind(r.slots)
        .bind(r.est_tokens)
        .bind(r.est_usd)
        .bind(r.expires_at)
        .execute(&self.pool)
        .await?;
        Ok(())
    }

    pub async fn route_release(&self, item_id: &str) -> Result<()> {
        sqlx::query(self.sql("DELETE FROM route_reservations WHERE item_id = ?"))
            .bind(item_id)
            .execute(&self.pool)
            .await?;
        Ok(())
    }

    /// Reservations still in force (expired ones are deleted first).
    pub async fn route_reservations(&self, now: i64) -> Result<Vec<RouteReservation>> {
        sqlx::query(self.sql("DELETE FROM route_reservations WHERE expires_at <= ?"))
            .bind(now)
            .execute(&self.pool)
            .await?;
        let rows = sqlx::query(self.sql(
            "SELECT item_id, node_id, provider, model, slots, est_tokens, est_usd, expires_at FROM route_reservations",
        ))
        .fetch_all(&self.pool)
        .await?;
        rows.iter()
            .map(|r| {
                Ok(RouteReservation {
                    item_id: r.try_get("item_id")?,
                    node_id: r.try_get("node_id")?,
                    provider: r.try_get("provider")?,
                    model: r.try_get("model")?,
                    slots: r.try_get("slots")?,
                    est_tokens: r.try_get("est_tokens")?,
                    est_usd: r.try_get("est_usd")?,
                    expires_at: r.try_get("expires_at")?,
                })
            })
            .collect()
    }

    // ---- credit --------------------------------------------------------------

    pub async fn provider_credits(&self) -> Result<Vec<ProviderCredit>> {
        let rows = sqlx::query(self.sql(
            "SELECT provider, balance_usd, source, as_of, low_at, exhausted_at, note, updated_at \
             FROM provider_credit ORDER BY provider",
        ))
        .fetch_all(&self.pool)
        .await?;
        rows.iter().map(credit_row).collect()
    }

    pub async fn provider_credit(&self, provider: &str) -> Result<Option<ProviderCredit>> {
        let row = sqlx::query(self.sql(
            "SELECT provider, balance_usd, source, as_of, low_at, exhausted_at, note, updated_at \
             FROM provider_credit WHERE provider = ?",
        ))
        .bind(provider)
        .fetch_optional(&self.pool)
        .await?;
        row.as_ref().map(credit_row).transpose()
    }

    pub async fn provider_credit_put(&self, c: &ProviderCredit) -> Result<()> {
        sqlx::query(self.sql("DELETE FROM provider_credit WHERE provider = ?"))
            .bind(&c.provider)
            .execute(&self.pool)
            .await?;
        sqlx::query(self.sql(
            "INSERT INTO provider_credit (provider, balance_usd, source, as_of, low_at, exhausted_at, note, updated_at) \
             VALUES (?, ?, ?, ?, ?, ?, ?, ?)",
        ))
        .bind(&c.provider)
        .bind(c.balance_usd)
        .bind(&c.source)
        .bind(c.as_of)
        .bind(c.low_at)
        .bind(c.exhausted_at)
        .bind(&c.note)
        .bind(now_ms())
        .execute(&self.pool)
        .await?;
        Ok(())
    }

    /// Dollars spent on `provider` since `since` (usage rows, local model
    /// usage is free and not counted).
    pub async fn provider_spend_since(&self, provider: &str, since: i64) -> Result<f64> {
        let row = sqlx::query(self.sql(
            "SELECT COALESCE(SUM(cost_usd), 0) AS s FROM usage_rows WHERE provider = ? AND at >= ?",
        ))
        .bind(provider)
        .bind(since)
        .fetch_one(&self.pool)
        .await?;
        Ok(row.try_get::<f64, _>("s").unwrap_or(0.0))
    }

    // ---- samples -------------------------------------------------------------

    /// Folds buckets in: min/max/sum/n combine, last is the newer bucket's.
    /// One statement per row; callers flush a bucket's worth at a time.
    pub async fn host_samples_merge(&self, rows: &[HostSample]) -> Result<()> {
        let mut tx = self.pool.begin().await?;
        for s in rows {
            let prior = sqlx::query(self.sql(&format!(
                "SELECT {SAMPLE_COLS} FROM host_samples WHERE node_id = ? AND signal = ? AND tier = ? AND bucket_ts = ?"
            )))
            .bind(&s.node_id)
            .bind(&s.signal)
            .bind(s.tier)
            .bind(s.bucket_ts)
            .fetch_optional(&mut *tx)
            .await?;
            match prior.as_ref().map(sample_row).transpose()? {
                Some(p) => {
                    sqlx::query(self.sql(
                        "UPDATE host_samples SET min_v = ?, max_v = ?, sum_v = ?, last_v = ?, n = ?, source = ? \
                         WHERE node_id = ? AND signal = ? AND tier = ? AND bucket_ts = ?",
                    ))
                    .bind(p.min_v.min(s.min_v))
                    .bind(p.max_v.max(s.max_v))
                    .bind(p.sum_v + s.sum_v)
                    .bind(s.last_v)
                    .bind(p.n + s.n)
                    .bind(&s.source)
                    .bind(&s.node_id)
                    .bind(&s.signal)
                    .bind(s.tier)
                    .bind(s.bucket_ts)
                    .execute(&mut *tx)
                    .await?;
                }
                None => {
                    sqlx::query(self.sql(&format!(
                        "INSERT INTO host_samples ({SAMPLE_COLS}) VALUES (?, ?, ?, ?, ?, ?, ?, ?, ?, ?)"
                    )))
                    .bind(&s.node_id)
                    .bind(&s.signal)
                    .bind(s.tier)
                    .bind(s.bucket_ts)
                    .bind(s.min_v)
                    .bind(s.max_v)
                    .bind(s.sum_v)
                    .bind(s.last_v)
                    .bind(s.n)
                    .bind(&s.source)
                    .execute(&mut *tx)
                    .await?;
                }
            }
        }
        tx.commit().await?;
        Ok(())
    }

    /// Replaces the roll-up buckets in `[from, to)` of `tier` with `rows`
    /// (a recompute from the finer tier: idempotent).
    pub async fn host_samples_replace(
        &self,
        tier: i64,
        from: i64,
        to: i64,
        rows: &[HostSample],
    ) -> Result<()> {
        let mut tx = self.pool.begin().await?;
        sqlx::query(
            self.sql(
                "DELETE FROM host_samples WHERE tier = ? AND bucket_ts >= ? AND bucket_ts < ?",
            ),
        )
        .bind(tier)
        .bind(from)
        .bind(to)
        .execute(&mut *tx)
        .await?;
        for s in rows {
            sqlx::query(self.sql(&format!(
                "INSERT INTO host_samples ({SAMPLE_COLS}) VALUES (?, ?, ?, ?, ?, ?, ?, ?, ?, ?)"
            )))
            .bind(&s.node_id)
            .bind(&s.signal)
            .bind(s.tier)
            .bind(s.bucket_ts)
            .bind(s.min_v)
            .bind(s.max_v)
            .bind(s.sum_v)
            .bind(s.last_v)
            .bind(s.n)
            .bind(&s.source)
            .execute(&mut *tx)
            .await?;
        }
        tx.commit().await?;
        Ok(())
    }

    /// Buckets of `tier` in `[from, to)`, for one node (all when empty).
    pub async fn host_samples(
        &self,
        node_id: &str,
        tier: i64,
        from: i64,
        to: i64,
    ) -> Result<Vec<HostSample>> {
        let (filter, by_node) = if node_id.is_empty() {
            ("", false)
        } else {
            ("AND node_id = ?", true)
        };
        let q = format!(
            "SELECT {SAMPLE_COLS} FROM host_samples WHERE tier = ? AND bucket_ts >= ? AND bucket_ts < ? {filter} \
             ORDER BY node_id, signal, bucket_ts"
        );
        let mut query = sqlx::query(self.sql(&q)).bind(tier).bind(from).bind(to);
        if by_node {
            query = query.bind(node_id);
        }
        let rows = query.fetch_all(&self.pool).await?;
        rows.iter().map(sample_row).collect()
    }

    /// Deletes buckets of `tier` older than `before`; how many went.
    pub async fn host_samples_expire(&self, tier: i64, before: i64) -> Result<u64> {
        Ok(
            sqlx::query(self.sql("DELETE FROM host_samples WHERE tier = ? AND bucket_ts < ?"))
                .bind(tier)
                .bind(before)
                .execute(&self.pool)
                .await?
                .rows_affected(),
        )
    }

    pub async fn host_samples_count(&self) -> Result<i64> {
        let row = sqlx::query(self.sql("SELECT COUNT(*) AS n FROM host_samples"))
            .fetch_one(&self.pool)
            .await?;
        Ok(row.try_get("n")?)
    }

    // ---- kind cache ----------------------------------------------------------

    pub async fn route_kind_cached(&self, input_hash: &str) -> Result<Option<(String, f64)>> {
        let row = sqlx::query(
            self.sql("SELECT task_kind, confidence FROM route_kind_cache WHERE input_hash = ?"),
        )
        .bind(input_hash)
        .fetch_optional(&self.pool)
        .await?;
        row.map(|r| Ok((r.try_get("task_kind")?, r.try_get("confidence")?)))
            .transpose()
    }

    pub async fn route_kind_cache_put(
        &self,
        input_hash: &str,
        kind: &str,
        confidence: f64,
        model: &str,
    ) -> Result<()> {
        sqlx::query(self.sql("DELETE FROM route_kind_cache WHERE input_hash = ?"))
            .bind(input_hash)
            .execute(&self.pool)
            .await?;
        sqlx::query(self.sql(
            "INSERT INTO route_kind_cache (input_hash, task_kind, confidence, model, created_at) VALUES (?, ?, ?, ?, ?)",
        ))
        .bind(input_hash)
        .bind(kind)
        .bind(confidence)
        .bind(model)
        .bind(now_ms())
        .execute(&self.pool)
        .await?;
        Ok(())
    }
}
