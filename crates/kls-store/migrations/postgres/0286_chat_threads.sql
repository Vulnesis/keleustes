-- Chat replies (kls-forge chat): the chat thread that carries a session's
-- question, and the messages already taken from chat (a channel may send
-- one twice).
CREATE TABLE chat_threads (
    connector TEXT NOT NULL,
    channel TEXT NOT NULL,
    thread TEXT NOT NULL,
    session_id TEXT NOT NULL,
    ask_id TEXT NOT NULL,
    url TEXT NOT NULL DEFAULT '',
    created_at BIGINT NOT NULL,
    PRIMARY KEY (connector, channel, thread)
);
CREATE INDEX chat_threads_ask ON chat_threads (session_id, ask_id);
CREATE TABLE chat_replies (
    connector TEXT NOT NULL,
    channel TEXT NOT NULL,
    message TEXT NOT NULL,
    taken_at BIGINT NOT NULL,
    PRIMARY KEY (connector, channel, message)
);
