-- Routing queue (kls-router): every unit of agent work waits here until a
-- (harness, model, host) is chosen for it. An item keeps its source event
-- verbatim (secrets scrubbed) so it can be retried, re-routed by hand or
-- requeued long after it was parked.

CREATE TABLE route_items (
    id            TEXT PRIMARY KEY,
    -- 'workflow', 'console', 'intake', 'a2a', 'job'.
    source        TEXT NOT NULL,
    -- What the item belongs to: a run step id, a dispatch id, a message id.
    source_ref    TEXT NOT NULL DEFAULT '',
    -- The trigger event or prompt as it arrived (JSON, capped, scrubbed).
    event_json    TEXT NOT NULL DEFAULT '{}',
    -- What to run: prompt, repo, agent/crew, labels, needs, pins (JSON).
    request_json  TEXT NOT NULL DEFAULT '{}',
    task_kind     TEXT NOT NULL DEFAULT '',
    -- 'pinned', 'rule', 'classifier', 'default'.
    kind_source   TEXT NOT NULL DEFAULT '',
    priority      INTEGER NOT NULL DEFAULT 3,
    -- 'queued', 'parked', 'routed', 'dispatched', 'done', 'failed',
    -- 'cancelled'.
    state         TEXT NOT NULL DEFAULT 'queued',
    -- The last decision: the choice and why every other candidate lost.
    decision_json TEXT NOT NULL DEFAULT '{}',
    -- A person's route: {nodeId, harness, provider, model, override}.
    pinned_json   TEXT NOT NULL DEFAULT '{}',
    attempts      INTEGER NOT NULL DEFAULT 0,
    -- Do not route again before this (the earliest known recovery).
    not_before    BIGINT NOT NULL DEFAULT 0,
    parked_at     BIGINT NOT NULL DEFAULT 0,
    park_reason   TEXT NOT NULL DEFAULT '',
    -- Who is routing it now (claim), and until when the claim holds.
    claimed_by    TEXT NOT NULL DEFAULT '',
    claim_until   BIGINT NOT NULL DEFAULT 0,
    created_at    BIGINT NOT NULL,
    updated_at    BIGINT NOT NULL
);
CREATE INDEX route_items_state ON route_items (state, priority, created_at);
CREATE INDEX route_items_source ON route_items (source, source_ref);

-- Capacity held for an item between the decision and the host's next status
-- report, so two items never take the last slot or the last of a window.
CREATE TABLE route_reservations (
    item_id     TEXT PRIMARY KEY,
    node_id     TEXT NOT NULL,
    provider    TEXT NOT NULL DEFAULT '',
    model       TEXT NOT NULL DEFAULT '',
    slots       INTEGER NOT NULL DEFAULT 1,
    est_tokens  BIGINT NOT NULL DEFAULT 0,
    est_usd     DOUBLE PRECISION NOT NULL DEFAULT 0,
    expires_at  BIGINT NOT NULL
);
CREATE INDEX route_reservations_node ON route_reservations (node_id);

-- Credit left on each provider key: read from the provider where it says
-- (OpenRouter), otherwise a balance the person entered less the spend
-- Keleustes tracked since.
CREATE TABLE provider_credit (
    provider    TEXT PRIMARY KEY,
    balance_usd DOUBLE PRECISION NOT NULL DEFAULT 0,
    -- 'api' or 'ledger'.
    source      TEXT NOT NULL DEFAULT 'ledger',
    -- When the balance was true (spend after this is subtracted).
    as_of       BIGINT NOT NULL DEFAULT 0,
    -- Warn below this many dollars.
    low_at      DOUBLE PRECISION NOT NULL DEFAULT 5,
    -- Set when a provider refused for lack of credit; cleared by a top-up
    -- or a fresh API read.
    exhausted_at BIGINT NOT NULL DEFAULT 0,
    note        TEXT NOT NULL DEFAULT '',
    updated_at  BIGINT NOT NULL
);

-- Host signals sampled into fixed, epoch-aligned buckets: one row per
-- (node, signal, bucket) however often a host reports, so storage grows
-- with hosts × signals × time and not with report rate. Tier 60 holds
-- one-minute buckets, 900 fifteen-minute and 3600 hourly roll-ups.
CREATE TABLE host_samples (
    node_id    TEXT NOT NULL,
    signal     TEXT NOT NULL,
    tier       INTEGER NOT NULL,
    bucket_ts  BIGINT NOT NULL,
    min_v      DOUBLE PRECISION NOT NULL,
    max_v      DOUBLE PRECISION NOT NULL,
    sum_v      DOUBLE PRECISION NOT NULL,
    last_v     DOUBLE PRECISION NOT NULL,
    n          INTEGER NOT NULL,
    source     TEXT NOT NULL DEFAULT '',
    PRIMARY KEY (node_id, signal, tier, bucket_ts)
);
CREATE INDEX host_samples_tier ON host_samples (tier, bucket_ts);

-- Task kinds the classifier gave, by input hash, so a repeated input costs
-- no second call.
CREATE TABLE route_kind_cache (
    input_hash  TEXT PRIMARY KEY,
    task_kind   TEXT NOT NULL,
    confidence  DOUBLE PRECISION NOT NULL,
    model       TEXT NOT NULL DEFAULT '',
    created_at  BIGINT NOT NULL
);
