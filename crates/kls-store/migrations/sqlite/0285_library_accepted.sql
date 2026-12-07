-- The text in force of every library file, and the one before it
-- (kls-core library_fs). A kind with no table of its own (recommendation
-- rules) runs from this text, never from the folder, so a broken edit
-- leaves the last working version in force. Shared by every install on the
-- database, unlike library_fs.
CREATE TABLE library_accepted (
    path TEXT PRIMARY KEY,
    kind TEXT NOT NULL,
    text TEXT NOT NULL,
    sha256 TEXT NOT NULL,
    prev_text TEXT,
    at BIGINT NOT NULL
);
CREATE INDEX library_accepted_kind ON library_accepted (kind);
