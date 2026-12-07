-- Sessions deleted from their host and from here (kls-core sessions::purge):
-- a host that replays one is acknowledged and its data dropped.
CREATE TABLE purged_sessions (
    session_id TEXT PRIMARY KEY,
    node_id TEXT NOT NULL,
    purged_at BIGINT NOT NULL
);
