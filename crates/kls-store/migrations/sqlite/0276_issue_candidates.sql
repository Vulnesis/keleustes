-- Candidate pull requests for one issue (the remediation workflow): a hard
-- problem is captured as an issue, several crews each try a different
-- strategy and open a pull request that refers to it, and a person merges
-- one. When one merges, Keleustes closes the others (their branches stay).
--
-- state: 'open', 'merged' or 'closed'.

CREATE TABLE issue_candidates (
    repo       TEXT NOT NULL,
    issue      BIGINT NOT NULL,
    pull       BIGINT NOT NULL,
    strategy   TEXT NOT NULL DEFAULT '',
    run_id     TEXT NOT NULL DEFAULT '',
    url        TEXT NOT NULL DEFAULT '',
    state      TEXT NOT NULL DEFAULT 'open',
    created_at BIGINT NOT NULL,
    updated_at BIGINT NOT NULL,
    PRIMARY KEY (repo, pull)
);

CREATE INDEX issue_candidates_issue ON issue_candidates (repo, issue);
