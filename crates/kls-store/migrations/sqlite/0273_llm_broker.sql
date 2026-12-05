-- Local model server brokers (docs/local-llm.md).
--
-- A broker is a node with kind 'broker': it joins with a broker token and
-- its certificate may call only the broker's RPCs. Providers point at a
-- model card and an active launch profile; switching the profile restarts
-- the server and keeps the served model name.
ALTER TABLE nodes ADD COLUMN kind TEXT NOT NULL DEFAULT 'node';
ALTER TABLE join_tokens ADD COLUMN kind TEXT NOT NULL DEFAULT 'node';

CREATE TABLE llm_model_cards (
    -- repo@revision
    id             TEXT PRIMARY KEY,
    repo           TEXT NOT NULL,
    revision       TEXT NOT NULL,
    etag           TEXT NOT NULL DEFAULT '',
    meta_json      TEXT NOT NULL DEFAULT '{}',
    artifacts_json TEXT NOT NULL DEFAULT '[]',
    -- Sanitised, capped, shown to the user only; never sent to a model or
    -- into the ledger.
    readme         TEXT NOT NULL DEFAULT '',
    fetched_at     BIGINT NOT NULL,
    -- The broker that fetched it ('' when Keleustes did).
    node_id        TEXT NOT NULL DEFAULT ''
);
CREATE INDEX llm_model_cards_repo ON llm_model_cards (repo);

CREATE TABLE llm_launch_profiles (
    id           TEXT PRIMARY KEY,
    card_id      TEXT NOT NULL DEFAULT '',
    name         TEXT NOT NULL,
    runtime      TEXT NOT NULL,
    -- The kls-llm-presets LaunchProfile, as JSON (validated on save).
    profile_json TEXT NOT NULL,
    preferred    BIGINT NOT NULL DEFAULT 0,
    builtin      BIGINT NOT NULL DEFAULT 0,
    -- {"<node id>": <ms>}: brokers where a readiness test passed.
    verified_json TEXT NOT NULL DEFAULT '{}',
    created_at   BIGINT NOT NULL,
    updated_at   BIGINT NOT NULL
);
CREATE INDEX llm_launch_profiles_card ON llm_launch_profiles (card_id);

CREATE TABLE llm_providers (
    id                TEXT PRIMARY KEY,
    name              TEXT NOT NULL,
    node_id           TEXT NOT NULL,
    card_id           TEXT NOT NULL DEFAULT '',
    profile_id        TEXT NOT NULL DEFAULT '',
    served_model_name TEXT NOT NULL,
    -- 1: Keleustes starts and stops the server; 0: attach to one running.
    managed           BIGINT NOT NULL DEFAULT 1,
    -- 1: the server should be running.
    enabled           BIGINT NOT NULL DEFAULT 0,
    -- 1: offered to belai hosts (library_install plus a vault grant).
    dispatch_enabled  BIGINT NOT NULL DEFAULT 0,
    -- 'auto', 'direct' or 'relay'.
    reach             TEXT NOT NULL DEFAULT 'auto',
    -- The broker proxy's base URL (http://host:port/v1), from its status.
    base_url          TEXT NOT NULL DEFAULT '',
    port              BIGINT NOT NULL DEFAULT 0,
    -- SHA-256 of the client key the broker accepts (hex); the key itself is
    -- a vault secret 'local-<id>'.
    key_sha256        TEXT NOT NULL DEFAULT '',
    created_at        BIGINT NOT NULL,
    updated_at        BIGINT NOT NULL
);
CREATE INDEX llm_providers_node ON llm_providers (node_id);

CREATE TABLE broker_status (
    node_id     TEXT PRIMARY KEY,
    at          BIGINT NOT NULL,
    status_json TEXT NOT NULL,
    caps_json   TEXT NOT NULL DEFAULT '{}',
    received_at BIGINT NOT NULL
);

-- One-minute buckets per server.
CREATE TABLE broker_metrics (
    node_id     TEXT NOT NULL,
    provider_id TEXT NOT NULL,
    at          BIGINT NOT NULL,
    gpu_util    DOUBLE PRECISION NOT NULL DEFAULT 0,
    vram_used   BIGINT NOT NULL DEFAULT 0,
    in_flight   BIGINT NOT NULL DEFAULT 0,
    queued      BIGINT NOT NULL DEFAULT 0,
    tok_s       DOUBLE PRECISION NOT NULL DEFAULT 0,
    ttft_p50_ms BIGINT NOT NULL DEFAULT 0,
    requests    BIGINT NOT NULL DEFAULT 0,
    errors      BIGINT NOT NULL DEFAULT 0,
    PRIMARY KEY (node_id, provider_id, at)
);
CREATE INDEX broker_metrics_at ON broker_metrics (at);

CREATE TABLE broker_log_lines (
    node_id TEXT NOT NULL,
    source  TEXT NOT NULL,
    seq     BIGINT NOT NULL,
    at      BIGINT NOT NULL,
    level   TEXT NOT NULL DEFAULT 'info',
    -- Scrubbed before it is stored.
    text    TEXT NOT NULL,
    PRIMARY KEY (node_id, source, seq)
);
CREATE INDEX broker_log_lines_at ON broker_log_lines (node_id, at);

CREATE TABLE llm_usage (
    node_id           TEXT NOT NULL,
    req_id            TEXT NOT NULL,
    provider_id       TEXT NOT NULL,
    at                BIGINT NOT NULL,
    model             TEXT NOT NULL DEFAULT '',
    session_id        TEXT NOT NULL DEFAULT '',
    prompt_tokens     BIGINT NOT NULL DEFAULT 0,
    completion_tokens BIGINT NOT NULL DEFAULT 0,
    cached_tokens     BIGINT NOT NULL DEFAULT 0,
    ttft_ms           BIGINT NOT NULL DEFAULT 0,
    duration_ms       BIGINT NOT NULL DEFAULT 0,
    status            BIGINT NOT NULL DEFAULT 0,
    -- 'direct' or 'relay'.
    via               TEXT NOT NULL DEFAULT 'direct',
    PRIMARY KEY (node_id, req_id)
);
CREATE INDEX llm_usage_at ON llm_usage (at);
