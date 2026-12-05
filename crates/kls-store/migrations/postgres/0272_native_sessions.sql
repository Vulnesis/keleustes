-- Keleustes native session adoption (harnesses.md G3, NodeFrame.native).
-- The past native sessions of third-party harnesses a host reports: metadata
-- only, never a transcript line or a path. A full frame replaces a node's
-- rows; deltas upsert and remove them. title and refusal are untrusted host
-- text, sanitized and capped on the way in.
CREATE TABLE native_sessions (
    node_id TEXT NOT NULL,
    key TEXT NOT NULL,
    harness TEXT NOT NULL DEFAULT '',
    native_id TEXT NOT NULL DEFAULT '',
    format TEXT NOT NULL DEFAULT '',
    cwd TEXT NOT NULL DEFAULT '',
    title TEXT NOT NULL DEFAULT '',
    modified_at BIGINT NOT NULL DEFAULT 0,
    size BIGINT NOT NULL DEFAULT 0,
    turns BIGINT NOT NULL DEFAULT 0,
    live TEXT NOT NULL DEFAULT 'idle',
    live_pid BIGINT NOT NULL DEFAULT 0,
    resumable BIGINT NOT NULL DEFAULT 0,
    teleportable BIGINT NOT NULL DEFAULT 0,
    cwd_offered BIGINT NOT NULL DEFAULT 0,
    refusal TEXT NOT NULL DEFAULT '',
    seen_at BIGINT NOT NULL DEFAULT 0,
    PRIMARY KEY (node_id, key)
);
CREATE INDEX native_sessions_node_modified ON native_sessions (node_id, modified_at);

-- Each adoption the owner asked for (resume, follow, teleport), with the
-- dispatch it sent and the session it became once the host reports one.
CREATE TABLE native_adoptions (
    id TEXT PRIMARY KEY,
    node_id TEXT NOT NULL,
    key TEXT NOT NULL,
    action TEXT NOT NULL,
    target_node TEXT NOT NULL DEFAULT '',
    dispatch_id TEXT NOT NULL DEFAULT '',
    teleport_id TEXT NOT NULL DEFAULT '',
    session_id TEXT NOT NULL DEFAULT '',
    actor TEXT NOT NULL DEFAULT '',
    at BIGINT NOT NULL,
    outcome TEXT NOT NULL DEFAULT ''
);
CREATE INDEX native_adoptions_dispatch ON native_adoptions (dispatch_id);
CREATE INDEX native_adoptions_session ON native_adoptions (session_id);
