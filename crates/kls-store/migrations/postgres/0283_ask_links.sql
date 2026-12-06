-- Checkpoint forge links (kls-core ask_links): the issue or pull request
-- that carries a session's pending question, so the checkpoint links to it
-- and a trusted comment there answers the question.
CREATE TABLE ask_links (
    session_id TEXT NOT NULL,
    ask_id TEXT NOT NULL,
    repo TEXT NOT NULL,
    number BIGINT NOT NULL,
    url TEXT NOT NULL,
    source TEXT NOT NULL,
    created_at BIGINT NOT NULL,
    answered_at BIGINT NOT NULL DEFAULT 0,
    PRIMARY KEY (session_id, ask_id)
);
CREATE INDEX ask_links_issue ON ask_links (repo, number);
