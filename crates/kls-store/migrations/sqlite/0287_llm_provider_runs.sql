-- What each local provider's server was last started with, and the last
-- launch profile that got it ready (kls-core llm::rollout). A changed
-- profile that does not get ready is replaced by that one.
CREATE TABLE llm_provider_runs (
    provider_id TEXT PRIMARY KEY,
    -- LaunchProfile JSON last sent to the broker, when, and the host action.
    sent_json   TEXT NOT NULL DEFAULT '',
    sent_at     BIGINT NOT NULL DEFAULT 0,
    action_id   TEXT NOT NULL DEFAULT '',
    -- The last one that got the server ready.
    ready_json  TEXT NOT NULL DEFAULT '',
    -- 0: settled; 1: the profile changed and is still to be sent; 2: sent,
    -- not ready yet.
    trial       BIGINT NOT NULL DEFAULT 0,
    -- The last one that did not get ready, and why.
    failed_json TEXT NOT NULL DEFAULT '',
    failed_why  TEXT NOT NULL DEFAULT '',
    failed_at   BIGINT NOT NULL DEFAULT 0
);

-- Servers already on were started with the profile as it is.
INSERT INTO llm_provider_runs (provider_id, sent_json)
SELECT p.id, l.profile_json
FROM llm_providers p JOIN llm_launch_profiles l ON l.id = p.profile_id
WHERE p.enabled = 1;
