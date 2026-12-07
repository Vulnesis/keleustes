-- Chat replies (kls-forge chat): the chat thread that carries a session's
-- question or a workflow run, and the messages already taken from chat (a
-- service may send one twice).
CREATE TABLE chat_threads (
    connector TEXT NOT NULL,
    channel TEXT NOT NULL,
    thread TEXT NOT NULL,
    alias TEXT NOT NULL DEFAULT '',
    session_id TEXT NOT NULL DEFAULT '',
    ask_id TEXT NOT NULL DEFAULT '',
    run_id TEXT NOT NULL DEFAULT '',
    url TEXT NOT NULL DEFAULT '',
    created_at BIGINT NOT NULL,
    PRIMARY KEY (connector, channel, thread)
);
CREATE INDEX chat_threads_ask ON chat_threads (session_id, ask_id);
CREATE INDEX chat_threads_run ON chat_threads (run_id);
CREATE TABLE chat_replies (
    connector TEXT NOT NULL,
    message TEXT NOT NULL,
    taken_at BIGINT NOT NULL,
    PRIMARY KEY (connector, message)
);
