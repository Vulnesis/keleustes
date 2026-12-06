//! Store: readiness (migration 0274). Machines, their reporters, the
//! repository and tool snapshots, and the user actions the readiness rules
//! raise. kls-readiness computes a [`ReadinessApply`] from a report and the
//! stored state; [`Store::readiness_apply`] writes it in one transaction.

use super::*;

#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct ReadinessHost {
    pub machine_key: String,
    pub hostname: String,
    pub os: String,
    pub arch: String,
    pub owner_reporter: String,
    /// "live", "stale", "archived".
    pub state: String,
    pub last_report_at: i64,
    pub last_digest: String,
    pub roots_json: String,
    pub git_global_json: String,
    pub keys_json: String,
    pub forge_clis_json: String,
    pub notes_json: String,
    pub first_seen_at: i64,
    pub updated_at: i64,
    /// Firewall and cloud wiring (`MachineContext`).
    pub machine_json: String,
}

#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct ReadinessReporter {
    pub machine_key: String,
    pub reporter_id: String,
    pub kind: String,
    pub priority: i64,
    pub generation: i64,
    pub version: String,
    pub last_report_at: i64,
}

#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct ReadinessRun {
    pub id: String,
    pub machine_key: String,
    pub reporter_id: String,
    pub trigger_kind: String,
    pub complete: bool,
    pub started_at: i64,
    pub finished_at: i64,
    pub repos: i64,
    pub new_actions: i64,
    pub reopened: i64,
    pub resolved: i64,
    pub error: String,
}

#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct ReadinessRepoRow {
    pub machine_key: String,
    pub path: String,
    pub worktree: bool,
    pub head: String,
    pub branch: String,
    pub detached: bool,
    pub dirty: bool,
    pub branches_json: String,
    pub remotes_json: String,
    pub git_json: String,
    pub commits_json: String,
    pub ci_json: String,
    pub first_seen_at: i64,
    pub last_seen_at: i64,
    pub last_seen_generation: i64,
    pub removed_at: i64,
    /// What the repository is built with (`RepoContext`).
    pub context_json: String,
}

#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct ReadinessToolRow {
    pub machine_key: String,
    pub name: String,
    pub path: String,
    pub version: String,
    pub last_seen_at: i64,
}

#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct ReadinessAction {
    pub id: String,
    pub fingerprint: String,
    pub rule_id: String,
    pub machine_key: String,
    pub repo_path: String,
    pub subject: String,
    pub severity: String,
    pub title: String,
    pub details_json: String,
    pub remedies_json: String,
    /// "open", "done", "dismissed", "archived".
    pub state: String,
    pub first_seen_at: i64,
    pub last_seen_at: i64,
    pub last_checked_at: i64,
    pub check_result_json: String,
    pub done_at: i64,
    pub done_by: String,
    pub reopened: i64,
}

#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct ReadinessRequest {
    pub id: String,
    pub machine_key: String,
    pub repos_json: String,
    pub action_id: String,
    pub state: String,
    pub requested_at: i64,
    pub taken_by: String,
    pub finished_at: i64,
    /// What a fix printed, or why it failed.
    pub result: String,
}

/// Which actions to list.
#[derive(Clone, Debug, Default)]
pub struct ReadinessActionQuery {
    /// Empty means every state but "archived".
    pub states: Vec<String>,
    pub machine_key: Option<String>,
    pub repo_path: Option<String>,
    pub limit: i64,
}

/// One report's effect, written atomically.
#[derive(Clone, Debug, Default)]
pub struct ReadinessApply {
    pub host: Option<ReadinessHost>,
    pub reporter: Option<ReadinessReporter>,
    pub repos: Vec<ReadinessRepoRow>,
    /// (machine key, path): repositories a complete report no longer found.
    pub removed: Vec<(String, String)>,
    /// Replaces the machine's tool list when Some.
    pub tools: Option<(String, Vec<ReadinessToolRow>)>,
    /// New actions (inserted; an existing fingerprint is updated instead).
    pub insert: Vec<ReadinessAction>,
    /// Changed actions, written whole by id.
    pub update: Vec<ReadinessAction>,
    pub run: Option<ReadinessRun>,
}

const HOST_COLS: &str = "machine_key, hostname, os, arch, owner_reporter, state, last_report_at, last_digest, \
     roots_json, git_global_json, keys_json, forge_clis_json, notes_json, first_seen_at, updated_at, machine_json";
const REPORTER_COLS: &str =
    "machine_key, reporter_id, kind, priority, generation, version, last_report_at";
const RUN_COLS: &str = "id, machine_key, reporter_id, trigger_kind, complete, started_at, finished_at, repos, \
     new_actions, reopened, resolved, error";
const REPO_COLS: &str = "machine_key, path, worktree, head, branch, detached, dirty, branches_json, remotes_json, \
     git_json, commits_json, ci_json, first_seen_at, last_seen_at, last_seen_generation, removed_at, context_json";
const TOOL_COLS: &str = "machine_key, name, path, version, last_seen_at";
const ACTION_COLS: &str = "id, fingerprint, rule_id, machine_key, repo_path, subject, severity, title, details_json, \
     remedies_json, state, first_seen_at, last_seen_at, last_checked_at, check_result_json, done_at, done_by, reopened";
const REQUEST_COLS: &str =
    "id, machine_key, repos_json, action_id, state, requested_at, taken_by, finished_at, result";

fn b(v: bool) -> i64 {
    v as i64
}

fn host_row(r: &AnyRow) -> Result<ReadinessHost> {
    Ok(ReadinessHost {
        machine_key: r.try_get("machine_key")?,
        hostname: r.try_get("hostname")?,
        os: r.try_get("os")?,
        arch: r.try_get("arch")?,
        owner_reporter: r.try_get("owner_reporter")?,
        state: r.try_get("state")?,
        last_report_at: r.try_get("last_report_at")?,
        last_digest: r.try_get("last_digest")?,
        roots_json: r.try_get("roots_json")?,
        git_global_json: r.try_get("git_global_json")?,
        keys_json: r.try_get("keys_json")?,
        forge_clis_json: r.try_get("forge_clis_json")?,
        notes_json: r.try_get("notes_json")?,
        first_seen_at: r.try_get("first_seen_at")?,
        updated_at: r.try_get("updated_at")?,
        machine_json: r.try_get("machine_json")?,
    })
}

fn reporter_row(r: &AnyRow) -> Result<ReadinessReporter> {
    Ok(ReadinessReporter {
        machine_key: r.try_get("machine_key")?,
        reporter_id: r.try_get("reporter_id")?,
        kind: r.try_get("kind")?,
        priority: r.try_get("priority")?,
        generation: r.try_get("generation")?,
        version: r.try_get("version")?,
        last_report_at: r.try_get("last_report_at")?,
    })
}

fn run_row(r: &AnyRow) -> Result<ReadinessRun> {
    Ok(ReadinessRun {
        id: r.try_get("id")?,
        machine_key: r.try_get("machine_key")?,
        reporter_id: r.try_get("reporter_id")?,
        trigger_kind: r.try_get("trigger_kind")?,
        complete: r.try_get::<i64, _>("complete")? != 0,
        started_at: r.try_get("started_at")?,
        finished_at: r.try_get("finished_at")?,
        repos: r.try_get("repos")?,
        new_actions: r.try_get("new_actions")?,
        reopened: r.try_get("reopened")?,
        resolved: r.try_get("resolved")?,
        error: r.try_get("error")?,
    })
}

fn repo_row(r: &AnyRow) -> Result<ReadinessRepoRow> {
    Ok(ReadinessRepoRow {
        machine_key: r.try_get("machine_key")?,
        path: r.try_get("path")?,
        worktree: r.try_get::<i64, _>("worktree")? != 0,
        head: r.try_get("head")?,
        branch: r.try_get("branch")?,
        detached: r.try_get::<i64, _>("detached")? != 0,
        dirty: r.try_get::<i64, _>("dirty")? != 0,
        branches_json: r.try_get("branches_json")?,
        remotes_json: r.try_get("remotes_json")?,
        git_json: r.try_get("git_json")?,
        commits_json: r.try_get("commits_json")?,
        ci_json: r.try_get("ci_json")?,
        first_seen_at: r.try_get("first_seen_at")?,
        last_seen_at: r.try_get("last_seen_at")?,
        last_seen_generation: r.try_get("last_seen_generation")?,
        removed_at: r.try_get("removed_at")?,
        context_json: r.try_get("context_json")?,
    })
}

fn tool_row(r: &AnyRow) -> Result<ReadinessToolRow> {
    Ok(ReadinessToolRow {
        machine_key: r.try_get("machine_key")?,
        name: r.try_get("name")?,
        path: r.try_get("path")?,
        version: r.try_get("version")?,
        last_seen_at: r.try_get("last_seen_at")?,
    })
}

fn action_row(r: &AnyRow) -> Result<ReadinessAction> {
    Ok(ReadinessAction {
        id: r.try_get("id")?,
        fingerprint: r.try_get("fingerprint")?,
        rule_id: r.try_get("rule_id")?,
        machine_key: r.try_get("machine_key")?,
        repo_path: r.try_get("repo_path")?,
        subject: r.try_get("subject")?,
        severity: r.try_get("severity")?,
        title: r.try_get("title")?,
        details_json: r.try_get("details_json")?,
        remedies_json: r.try_get("remedies_json")?,
        state: r.try_get("state")?,
        first_seen_at: r.try_get("first_seen_at")?,
        last_seen_at: r.try_get("last_seen_at")?,
        last_checked_at: r.try_get("last_checked_at")?,
        check_result_json: r.try_get("check_result_json")?,
        done_at: r.try_get("done_at")?,
        done_by: r.try_get("done_by")?,
        reopened: r.try_get("reopened")?,
    })
}

fn request_row(r: &AnyRow) -> Result<ReadinessRequest> {
    Ok(ReadinessRequest {
        id: r.try_get("id")?,
        machine_key: r.try_get("machine_key")?,
        repos_json: r.try_get("repos_json")?,
        action_id: r.try_get("action_id")?,
        state: r.try_get("state")?,
        requested_at: r.try_get("requested_at")?,
        taken_by: r.try_get("taken_by")?,
        finished_at: r.try_get("finished_at")?,
        result: r.try_get("result")?,
    })
}

type Tx = sqlx::Transaction<'static, sqlx::Any>;

impl Store {
    // ---- reads -------------------------------------------------------------

    pub async fn readiness_host(&self, machine_key: &str) -> Result<Option<ReadinessHost>> {
        let q = format!("SELECT {HOST_COLS} FROM readiness_hosts WHERE machine_key = ?");
        let row = sqlx::query(self.sql(&q))
            .bind(machine_key)
            .fetch_optional(&self.pool)
            .await?;
        row.as_ref().map(host_row).transpose()
    }

    pub async fn readiness_hosts(&self) -> Result<Vec<ReadinessHost>> {
        let q = format!("SELECT {HOST_COLS} FROM readiness_hosts ORDER BY hostname, machine_key");
        let rows = sqlx::query(self.sql(&q)).fetch_all(&self.pool).await?;
        rows.iter().map(host_row).collect()
    }

    pub async fn readiness_reporters(&self, machine_key: &str) -> Result<Vec<ReadinessReporter>> {
        let q = format!(
            "SELECT {REPORTER_COLS} FROM readiness_reporters WHERE machine_key = ? ORDER BY priority DESC, reporter_id"
        );
        let rows = sqlx::query(self.sql(&q))
            .bind(machine_key)
            .fetch_all(&self.pool)
            .await?;
        rows.iter().map(reporter_row).collect()
    }

    /// Repositories of a machine; removed ones only when asked.
    pub async fn readiness_repos(
        &self,
        machine_key: &str,
        include_removed: bool,
    ) -> Result<Vec<ReadinessRepoRow>> {
        let q = if include_removed {
            format!("SELECT {REPO_COLS} FROM readiness_repos WHERE machine_key = ? ORDER BY path")
        } else {
            format!(
                "SELECT {REPO_COLS} FROM readiness_repos WHERE machine_key = ? AND removed_at = 0 ORDER BY path"
            )
        };
        let rows = sqlx::query(self.sql(&q))
            .bind(machine_key)
            .fetch_all(&self.pool)
            .await?;
        rows.iter().map(repo_row).collect()
    }

    pub async fn readiness_tools(&self, machine_key: &str) -> Result<Vec<ReadinessToolRow>> {
        let q =
            format!("SELECT {TOOL_COLS} FROM readiness_tools WHERE machine_key = ? ORDER BY name");
        let rows = sqlx::query(self.sql(&q))
            .bind(machine_key)
            .fetch_all(&self.pool)
            .await?;
        rows.iter().map(tool_row).collect()
    }

    pub async fn readiness_action(&self, id: &str) -> Result<Option<ReadinessAction>> {
        let q = format!("SELECT {ACTION_COLS} FROM readiness_actions WHERE id = ?");
        let row = sqlx::query(self.sql(&q))
            .bind(id)
            .fetch_optional(&self.pool)
            .await?;
        row.as_ref().map(action_row).transpose()
    }

    /// Every action of a machine in any state, for reconciling.
    pub async fn readiness_actions_for(&self, machine_key: &str) -> Result<Vec<ReadinessAction>> {
        let q = format!("SELECT {ACTION_COLS} FROM readiness_actions WHERE machine_key = ?");
        let rows = sqlx::query(self.sql(&q))
            .bind(machine_key)
            .fetch_all(&self.pool)
            .await?;
        rows.iter().map(action_row).collect()
    }

    pub async fn readiness_actions(
        &self,
        f: &ReadinessActionQuery,
    ) -> Result<Vec<ReadinessAction>> {
        let mut q = format!("SELECT {ACTION_COLS} FROM readiness_actions WHERE 1 = 1");
        if f.states.is_empty() {
            q.push_str(" AND state <> 'archived'");
        } else {
            q.push_str(" AND state IN (");
            q.push_str(&vec!["?"; f.states.len()].join(", "));
            q.push(')');
        }
        if f.machine_key.is_some() {
            q.push_str(" AND machine_key = ?");
        }
        if f.repo_path.is_some() {
            q.push_str(" AND repo_path = ?");
        }
        q.push_str(
            " ORDER BY CASE state WHEN 'open' THEN 0 ELSE 1 END, \
             CASE severity WHEN 'high' THEN 0 WHEN 'medium' THEN 1 WHEN 'low' THEN 2 ELSE 3 END, \
             machine_key, repo_path, rule_id, subject LIMIT ?",
        );
        let mut query = sqlx::query(self.sql(&q));
        for s in &f.states {
            query = query.bind(s.clone());
        }
        if let Some(m) = &f.machine_key {
            query = query.bind(m.clone());
        }
        if let Some(r) = &f.repo_path {
            query = query.bind(r.clone());
        }
        let limit = if f.limit > 0 { f.limit } else { 1000 };
        let rows = query.bind(limit).fetch_all(&self.pool).await?;
        rows.iter().map(action_row).collect()
    }

    /// Open actions per machine, skipping stale and archived machines.
    pub async fn readiness_open_count(&self) -> Result<i64> {
        let row = sqlx::query(self.sql(
            "SELECT COUNT(*) AS n FROM readiness_actions a JOIN readiness_hosts h \
             ON h.machine_key = a.machine_key WHERE a.state = 'open' AND h.state = 'live'",
        ))
        .fetch_one(&self.pool)
        .await?;
        Ok(row.try_get("n")?)
    }

    pub async fn readiness_runs(&self, limit: i64) -> Result<Vec<ReadinessRun>> {
        let q = format!("SELECT {RUN_COLS} FROM readiness_runs ORDER BY started_at DESC LIMIT ?");
        let rows = sqlx::query(self.sql(&q))
            .bind(limit)
            .fetch_all(&self.pool)
            .await?;
        rows.iter().map(run_row).collect()
    }

    // ---- writes ------------------------------------------------------------

    /// Writes one report's effect in a single transaction.
    pub async fn readiness_apply(&self, a: &ReadinessApply) -> Result<()> {
        let mut tx = self.begin_write().await?;
        if let Some(h) = &a.host {
            self.lock_key(&mut tx, &format!("readiness:{}", h.machine_key))
                .await?;
            self.put_host(&mut tx, h).await?;
        }
        if let Some(r) = &a.reporter {
            self.put_reporter(&mut tx, r).await?;
        }
        for r in &a.repos {
            self.put_repo(&mut tx, r).await?;
        }
        for (m, p) in &a.removed {
            sqlx::query(self.sql(
                "UPDATE readiness_repos SET removed_at = ? WHERE machine_key = ? AND path = ? AND removed_at = 0",
            ))
            .bind(now_ms())
            .bind(m)
            .bind(p)
            .execute(&mut *tx)
            .await?;
        }
        if let Some((m, tools)) = &a.tools {
            sqlx::query(self.sql("DELETE FROM readiness_tools WHERE machine_key = ?"))
                .bind(m)
                .execute(&mut *tx)
                .await?;
            for t in tools {
                let q = format!("INSERT INTO readiness_tools ({TOOL_COLS}) VALUES (?, ?, ?, ?, ?)");
                sqlx::query(self.sql(&q))
                    .bind(&t.machine_key)
                    .bind(&t.name)
                    .bind(&t.path)
                    .bind(&t.version)
                    .bind(t.last_seen_at)
                    .execute(&mut *tx)
                    .await?;
            }
        }
        for x in &a.insert {
            self.put_action(&mut tx, x, true).await?;
        }
        for x in &a.update {
            self.put_action(&mut tx, x, false).await?;
        }
        if let Some(r) = &a.run {
            let q = format!(
                "INSERT INTO readiness_runs ({RUN_COLS}) VALUES (?, ?, ?, ?, ?, ?, ?, ?, ?, ?, ?, ?)"
            );
            sqlx::query(self.sql(&q))
                .bind(&r.id)
                .bind(&r.machine_key)
                .bind(&r.reporter_id)
                .bind(&r.trigger_kind)
                .bind(b(r.complete))
                .bind(r.started_at)
                .bind(r.finished_at)
                .bind(r.repos)
                .bind(r.new_actions)
                .bind(r.reopened)
                .bind(r.resolved)
                .bind(&r.error)
                .execute(&mut *tx)
                .await?;
        }
        tx.commit().await?;
        Ok(())
    }

    async fn put_host(&self, tx: &mut Tx, h: &ReadinessHost) -> Result<()> {
        let q = format!(
            "INSERT INTO readiness_hosts ({HOST_COLS}) VALUES (?, ?, ?, ?, ?, ?, ?, ?, ?, ?, ?, ?, ?, ?, ?, ?) \
             ON CONFLICT (machine_key) DO UPDATE SET hostname = excluded.hostname, os = excluded.os, \
             arch = excluded.arch, owner_reporter = excluded.owner_reporter, state = excluded.state, \
             last_report_at = excluded.last_report_at, last_digest = excluded.last_digest, \
             roots_json = excluded.roots_json, git_global_json = excluded.git_global_json, \
             keys_json = excluded.keys_json, forge_clis_json = excluded.forge_clis_json, \
             notes_json = excluded.notes_json, updated_at = excluded.updated_at, \
             machine_json = excluded.machine_json"
        );
        sqlx::query(self.sql(&q))
            .bind(&h.machine_key)
            .bind(&h.hostname)
            .bind(&h.os)
            .bind(&h.arch)
            .bind(&h.owner_reporter)
            .bind(&h.state)
            .bind(h.last_report_at)
            .bind(&h.last_digest)
            .bind(&h.roots_json)
            .bind(&h.git_global_json)
            .bind(&h.keys_json)
            .bind(&h.forge_clis_json)
            .bind(&h.notes_json)
            .bind(h.first_seen_at)
            .bind(h.updated_at)
            .bind(&h.machine_json)
            .execute(&mut **tx)
            .await?;
        Ok(())
    }

    async fn put_reporter(&self, tx: &mut Tx, r: &ReadinessReporter) -> Result<()> {
        let q = format!(
            "INSERT INTO readiness_reporters ({REPORTER_COLS}) VALUES (?, ?, ?, ?, ?, ?, ?) \
             ON CONFLICT (machine_key, reporter_id) DO UPDATE SET kind = excluded.kind, \
             priority = excluded.priority, generation = excluded.generation, version = excluded.version, \
             last_report_at = excluded.last_report_at"
        );
        sqlx::query(self.sql(&q))
            .bind(&r.machine_key)
            .bind(&r.reporter_id)
            .bind(&r.kind)
            .bind(r.priority)
            .bind(r.generation)
            .bind(&r.version)
            .bind(r.last_report_at)
            .execute(&mut **tx)
            .await?;
        Ok(())
    }

    async fn put_repo(&self, tx: &mut Tx, r: &ReadinessRepoRow) -> Result<()> {
        let q = format!(
            "INSERT INTO readiness_repos ({REPO_COLS}) VALUES (?, ?, ?, ?, ?, ?, ?, ?, ?, ?, ?, ?, ?, ?, ?, ?, ?) \
             ON CONFLICT (machine_key, path) DO UPDATE SET worktree = excluded.worktree, head = excluded.head, \
             branch = excluded.branch, detached = excluded.detached, dirty = excluded.dirty, \
             branches_json = excluded.branches_json, remotes_json = excluded.remotes_json, \
             git_json = excluded.git_json, commits_json = excluded.commits_json, ci_json = excluded.ci_json, \
             context_json = excluded.context_json, \
             last_seen_at = excluded.last_seen_at, last_seen_generation = excluded.last_seen_generation, \
             removed_at = 0"
        );
        sqlx::query(self.sql(&q))
            .bind(&r.machine_key)
            .bind(&r.path)
            .bind(b(r.worktree))
            .bind(&r.head)
            .bind(&r.branch)
            .bind(b(r.detached))
            .bind(b(r.dirty))
            .bind(&r.branches_json)
            .bind(&r.remotes_json)
            .bind(&r.git_json)
            .bind(&r.commits_json)
            .bind(&r.ci_json)
            .bind(r.first_seen_at)
            .bind(r.last_seen_at)
            .bind(r.last_seen_generation)
            .bind(r.removed_at)
            .bind(&r.context_json)
            .execute(&mut **tx)
            .await?;
        Ok(())
    }

    async fn put_action(&self, tx: &mut Tx, x: &ReadinessAction, insert: bool) -> Result<()> {
        if insert {
            // A fingerprint raced in by another writer keeps its id.
            let q = format!(
                "INSERT INTO readiness_actions ({ACTION_COLS}) VALUES (?, ?, ?, ?, ?, ?, ?, ?, ?, ?, ?, ?, ?, ?, ?, ?, ?, ?) \
                 ON CONFLICT (fingerprint) DO UPDATE SET severity = excluded.severity, title = excluded.title, \
                 details_json = excluded.details_json, remedies_json = excluded.remedies_json, \
                 last_seen_at = excluded.last_seen_at"
            );
            sqlx::query(self.sql(&q))
                .bind(&x.id)
                .bind(&x.fingerprint)
                .bind(&x.rule_id)
                .bind(&x.machine_key)
                .bind(&x.repo_path)
                .bind(&x.subject)
                .bind(&x.severity)
                .bind(&x.title)
                .bind(&x.details_json)
                .bind(&x.remedies_json)
                .bind(&x.state)
                .bind(x.first_seen_at)
                .bind(x.last_seen_at)
                .bind(x.last_checked_at)
                .bind(&x.check_result_json)
                .bind(x.done_at)
                .bind(&x.done_by)
                .bind(x.reopened)
                .execute(&mut **tx)
                .await?;
        } else {
            sqlx::query(self.sql(
                "UPDATE readiness_actions SET severity = ?, title = ?, details_json = ?, remedies_json = ?, \
                 state = ?, last_seen_at = ?, last_checked_at = ?, check_result_json = ?, done_at = ?, \
                 done_by = ?, reopened = ? WHERE id = ?",
            ))
            .bind(&x.severity)
            .bind(&x.title)
            .bind(&x.details_json)
            .bind(&x.remedies_json)
            .bind(&x.state)
            .bind(x.last_seen_at)
            .bind(x.last_checked_at)
            .bind(&x.check_result_json)
            .bind(x.done_at)
            .bind(&x.done_by)
            .bind(x.reopened)
            .bind(&x.id)
            .execute(&mut **tx)
            .await?;
        }
        Ok(())
    }

    /// Writes one action (a mark-done check, a dismissal).
    pub async fn readiness_update_action(&self, x: &ReadinessAction) -> Result<()> {
        let mut tx = self.begin_write().await?;
        self.put_action(&mut tx, x, false).await?;
        tx.commit().await?;
        Ok(())
    }

    /// Sets a machine's state ("live", "stale", "archived").
    pub async fn readiness_set_host_state(&self, machine_key: &str, state: &str) -> Result<()> {
        sqlx::query(
            self.sql("UPDATE readiness_hosts SET state = ?, updated_at = ? WHERE machine_key = ?"),
        )
        .bind(state)
        .bind(now_ms())
        .bind(machine_key)
        .execute(&self.pool)
        .await?;
        Ok(())
    }

    /// Moves every open action of a machine to `to` (e.g. "archived"), or
    /// archived ones back to "open". Returns how many changed.
    pub async fn readiness_move_actions(
        &self,
        machine_key: &str,
        from: &str,
        to: &str,
    ) -> Result<u64> {
        let r = sqlx::query(
            self.sql("UPDATE readiness_actions SET state = ? WHERE machine_key = ? AND state = ?"),
        )
        .bind(to)
        .bind(machine_key)
        .bind(from)
        .execute(&self.pool)
        .await?;
        Ok(r.rows_affected())
    }

    // ---- requests ----------------------------------------------------------

    pub async fn readiness_request(&self, r: &ReadinessRequest) -> Result<()> {
        let q = format!(
            "INSERT INTO readiness_requests ({REQUEST_COLS}) VALUES (?, ?, ?, ?, ?, ?, ?, ?, ?)"
        );
        sqlx::query(self.sql(&q))
            .bind(&r.id)
            .bind(&r.machine_key)
            .bind(&r.repos_json)
            .bind(&r.action_id)
            .bind(&r.state)
            .bind(r.requested_at)
            .bind(&r.taken_by)
            .bind(r.finished_at)
            .bind(&r.result)
            .execute(&self.pool)
            .await?;
        Ok(())
    }

    /// Claims the pending requests for a machine.
    pub async fn readiness_take_requests(
        &self,
        machine_key: &str,
        by: &str,
    ) -> Result<Vec<ReadinessRequest>> {
        let mut tx = self.begin_write().await?;
        self.lock_key(&mut tx, &format!("readiness-req:{machine_key}"))
            .await?;
        let q = format!(
            "SELECT {REQUEST_COLS} FROM readiness_requests WHERE machine_key = ? AND state = 'pending' ORDER BY requested_at"
        );
        let rows = sqlx::query(self.sql(&q))
            .bind(machine_key)
            .fetch_all(&mut *tx)
            .await?;
        let mut out: Vec<ReadinessRequest> = rows.iter().map(request_row).collect::<Result<_>>()?;
        for r in &mut out {
            sqlx::query(
                self.sql(
                    "UPDATE readiness_requests SET state = 'taken', taken_by = ? WHERE id = ?",
                ),
            )
            .bind(by)
            .bind(&r.id)
            .execute(&mut *tx)
            .await?;
            r.state = "taken".into();
            r.taken_by = by.into();
        }
        tx.commit().await?;
        Ok(out)
    }

    pub async fn readiness_finish_request(
        &self,
        id: &str,
        state: &str,
        result: &str,
    ) -> Result<()> {
        sqlx::query(self.sql(
            "UPDATE readiness_requests SET state = ?, finished_at = ?, result = ? WHERE id = ?",
        ))
        .bind(state)
        .bind(now_ms())
        .bind(result)
        .bind(id)
        .execute(&self.pool)
        .await?;
        Ok(())
    }

    pub async fn readiness_request_by_id(&self, id: &str) -> Result<Option<ReadinessRequest>> {
        let q = format!("SELECT {REQUEST_COLS} FROM readiness_requests WHERE id = ?");
        let row = sqlx::query(self.sql(&q))
            .bind(id)
            .fetch_optional(&self.pool)
            .await?;
        row.as_ref().map(request_row).transpose()
    }
}
