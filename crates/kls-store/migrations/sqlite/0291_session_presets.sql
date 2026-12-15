-- Named New session settings (kls-core sessions::presets): the agent and its
-- options, without the task or the directory.
CREATE TABLE session_presets (
    id TEXT PRIMARY KEY,
    name TEXT NOT NULL UNIQUE,
    -- '' for belai, else the harness id.
    harness TEXT NOT NULL DEFAULT '',
    -- The node it was made on; NULL for any.
    node_id TEXT,
    fields_json TEXT NOT NULL,
    created_at BIGINT NOT NULL,
    updated_at BIGINT NOT NULL
);
