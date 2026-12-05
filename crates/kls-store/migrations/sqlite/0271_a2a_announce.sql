-- Keleustes Phase 2: A2A announce and mandatory acks (harnesses.md).
-- An announce is one parent row (kind 'announce', no to_agent) plus one
-- addressed delivery row per reachable recipient, each carrying
-- broadcast_id = the parent's id. A reply or an ack names the envelope it
-- answers in reply_to and takes that envelope's thread.
ALTER TABLE a2a_messages ADD COLUMN kind TEXT NOT NULL DEFAULT '';
ALTER TABLE a2a_messages ADD COLUMN reply_to TEXT NOT NULL DEFAULT '';
ALTER TABLE a2a_messages ADD COLUMN decision TEXT NOT NULL DEFAULT '';
ALTER TABLE a2a_messages ADD COLUMN broadcast_id TEXT NOT NULL DEFAULT '';
CREATE INDEX a2a_messages_reply_to ON a2a_messages (reply_to);
CREATE INDEX a2a_messages_broadcast ON a2a_messages (broadcast_id);

-- Where each recipient of an announce stands: pending, noop, plan, expired
-- or unreachable. The recipient list is the snapshot taken at send time.
CREATE TABLE a2a_recipients (
    broadcast_id TEXT NOT NULL,
    agent_id     TEXT NOT NULL,
    node_id      TEXT NOT NULL DEFAULT '',
    node_name    TEXT NOT NULL DEFAULT '',
    harness      TEXT NOT NULL DEFAULT '',
    status       TEXT NOT NULL,
    ack_id       TEXT NOT NULL DEFAULT '',
    at           BIGINT NOT NULL,
    expires_at   BIGINT NOT NULL,
    PRIMARY KEY (broadcast_id, agent_id)
);
CREATE INDEX a2a_recipients_due ON a2a_recipients (status, expires_at);
