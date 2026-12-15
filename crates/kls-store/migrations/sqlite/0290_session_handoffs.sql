-- What Keleustes applies to a session after it starts and before it hands
-- the session to the person (kls-core sessions::handoff), by dispatch.
CREATE TABLE session_handoffs (
    dispatch_id TEXT PRIMARY KEY,
    session_id TEXT NOT NULL DEFAULT '',
    -- JSON array of steps.
    steps TEXT NOT NULL,
    -- "starting", "applying", "ready".
    state TEXT NOT NULL,
    done BIGINT NOT NULL DEFAULT 0,
    -- The inbox item of the step in flight; '' when none.
    waiting TEXT NOT NULL DEFAULT '',
    -- JSON array of {step, outcome, detail}.
    notes TEXT NOT NULL DEFAULT '[]',
    created_at BIGINT NOT NULL,
    updated_at BIGINT NOT NULL
);
CREATE INDEX session_handoffs_session ON session_handoffs (session_id);
