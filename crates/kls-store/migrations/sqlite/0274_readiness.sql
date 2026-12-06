-- Readiness: what each machine offers the factory (repositories, CI tools,
-- forge CLI sign-in, identity and signing), and the user actions that close
-- the gaps. Reports come from kls-scan wherever a Keleustes-family process
-- runs; the rules in kls-readiness turn them into actions.
--
-- A machine is keyed by sha256(machine id + OS user). Facts are snapshots
-- per machine: a complete report retires repositories it no longer finds
-- (removed_at), a partial one only adds. Actions are never deleted: they
-- move between open, done, dismissed and archived.

CREATE TABLE readiness_hosts (
    machine_key    TEXT PRIMARY KEY,
    hostname       TEXT NOT NULL DEFAULT '',
    os             TEXT NOT NULL DEFAULT '',
    arch           TEXT NOT NULL DEFAULT '',
    -- The reporter that owns readiness for this machine (see
    -- readiness_reporters), e.g. 'local' or a node id.
    owner_reporter TEXT NOT NULL DEFAULT '',
    -- 'live', 'stale', 'archived'.
    state          TEXT NOT NULL DEFAULT 'live',
    last_report_at BIGINT NOT NULL DEFAULT 0,
    last_digest    TEXT NOT NULL DEFAULT '',
    -- Home-relative roots of the last complete walk, JSON array.
    roots_json     TEXT NOT NULL DEFAULT '[]',
    -- Global git config, keys and forge CLI state from the last report.
    git_global_json TEXT NOT NULL DEFAULT '{}',
    keys_json      TEXT NOT NULL DEFAULT '[]',
    forge_clis_json TEXT NOT NULL DEFAULT '[]',
    notes_json     TEXT NOT NULL DEFAULT '[]',
    first_seen_at  BIGINT NOT NULL,
    updated_at     BIGINT NOT NULL
);

-- Every process that reports for a machine. One owns it (highest priority
-- that is live); the others are told to stand down.
CREATE TABLE readiness_reporters (
    machine_key    TEXT NOT NULL,
    -- 'local' for this Keleustes, 'db:<server id>' for a headless Keleustes
    -- on the same database, else the node id.
    reporter_id    TEXT NOT NULL,
    -- 'keleustes-main', 'keleustes-satellite', 'keleustes-headless-db',
    -- 'broker', 'belai', ...
    kind           TEXT NOT NULL,
    priority       BIGINT NOT NULL,
    generation     BIGINT NOT NULL DEFAULT 0,
    version        TEXT NOT NULL DEFAULT '',
    last_report_at BIGINT NOT NULL DEFAULT 0,
    PRIMARY KEY (machine_key, reporter_id)
);

CREATE TABLE readiness_runs (
    id           TEXT PRIMARY KEY,
    machine_key  TEXT NOT NULL,
    reporter_id  TEXT NOT NULL DEFAULT '',
    -- 'startup', 'owner', 'interval', 'node', 'check', 'watch'.
    trigger_kind TEXT NOT NULL DEFAULT '',
    complete     BIGINT NOT NULL DEFAULT 0,
    started_at   BIGINT NOT NULL,
    finished_at  BIGINT NOT NULL DEFAULT 0,
    repos        BIGINT NOT NULL DEFAULT 0,
    new_actions  BIGINT NOT NULL DEFAULT 0,
    reopened     BIGINT NOT NULL DEFAULT 0,
    resolved     BIGINT NOT NULL DEFAULT 0,
    error        TEXT NOT NULL DEFAULT ''
);
CREATE INDEX readiness_runs_at ON readiness_runs (started_at);

CREATE TABLE readiness_repos (
    machine_key    TEXT NOT NULL,
    -- Home-relative.
    path           TEXT NOT NULL,
    worktree       BIGINT NOT NULL DEFAULT 0,
    head           TEXT NOT NULL DEFAULT '',
    branch         TEXT NOT NULL DEFAULT '',
    detached       BIGINT NOT NULL DEFAULT 0,
    dirty          BIGINT NOT NULL DEFAULT 0,
    branches_json  TEXT NOT NULL DEFAULT '[]',
    -- Remotes, each with the open pull requests and issues main found.
    remotes_json   TEXT NOT NULL DEFAULT '[]',
    git_json       TEXT NOT NULL DEFAULT '{}',
    commits_json   TEXT NOT NULL DEFAULT '[]',
    ci_json        TEXT NOT NULL DEFAULT '[]',
    first_seen_at  BIGINT NOT NULL,
    last_seen_at   BIGINT NOT NULL,
    last_seen_generation BIGINT NOT NULL DEFAULT 0,
    -- Set when a complete report no longer finds it; cleared if it returns.
    removed_at     BIGINT NOT NULL DEFAULT 0,
    PRIMARY KEY (machine_key, path)
);

CREATE TABLE readiness_tools (
    machine_key  TEXT NOT NULL,
    name         TEXT NOT NULL,
    path         TEXT NOT NULL DEFAULT '',
    version      TEXT NOT NULL DEFAULT '',
    last_seen_at BIGINT NOT NULL,
    PRIMARY KEY (machine_key, name)
);

CREATE TABLE readiness_actions (
    id              TEXT PRIMARY KEY,
    -- rule|machine|repo|subject: one row per gap, ever.
    fingerprint     TEXT NOT NULL UNIQUE,
    rule_id         TEXT NOT NULL,
    machine_key     TEXT NOT NULL,
    repo_path       TEXT NOT NULL DEFAULT '',
    subject         TEXT NOT NULL DEFAULT '',
    -- 'info', 'low', 'medium', 'high'.
    severity        TEXT NOT NULL DEFAULT 'medium',
    title           TEXT NOT NULL,
    details_json    TEXT NOT NULL DEFAULT '{}',
    remedies_json   TEXT NOT NULL DEFAULT '[]',
    -- 'open', 'done', 'dismissed', 'archived'.
    state           TEXT NOT NULL DEFAULT 'open',
    first_seen_at   BIGINT NOT NULL,
    last_seen_at    BIGINT NOT NULL,
    last_checked_at BIGINT NOT NULL DEFAULT 0,
    -- The last mark-done check: {"ok": bool, "problems": [...], "at": ms}.
    check_result_json TEXT NOT NULL DEFAULT '{}',
    done_at         BIGINT NOT NULL DEFAULT 0,
    -- 'scan', 'owner', 'gone', or the person.
    done_by         TEXT NOT NULL DEFAULT '',
    -- How often it came back after being done.
    reopened        BIGINT NOT NULL DEFAULT 0
);
CREATE INDEX readiness_actions_state ON readiness_actions (state, machine_key);
CREATE INDEX readiness_actions_repo ON readiness_actions (machine_key, repo_path);

-- Rescans asked of a reporter that cannot be reached over a link (a
-- headless Keleustes sharing this database polls them).
CREATE TABLE readiness_requests (
    id           TEXT PRIMARY KEY,
    machine_key  TEXT NOT NULL,
    -- {"repos": [...], "machineOnly": bool, "fix": {"fix", "args"}}: the
    -- repositories to rescan (none: everything), and a fix to run first.
    repos_json   TEXT NOT NULL DEFAULT '{}',
    action_id    TEXT NOT NULL DEFAULT '',
    -- 'pending', 'taken', 'done', 'failed', 'lapsed'.
    state        TEXT NOT NULL DEFAULT 'pending',
    requested_at BIGINT NOT NULL,
    taken_by     TEXT NOT NULL DEFAULT '',
    finished_at  BIGINT NOT NULL DEFAULT 0,
    -- What a fix printed, or why it failed.
    result       TEXT NOT NULL DEFAULT ''
);
CREATE INDEX readiness_requests_machine ON readiness_requests (machine_key, state);
