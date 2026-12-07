-- One index per library folder (kls-core library_fs). Processes that share
-- a database each have their own folder: with one index between them, a
-- file missing from one folder read as a deletion everywhere. Rows from
-- before this have an empty folder until the folder they describe claims
-- them.
CREATE TABLE library_fs_by_folder (
    folder TEXT NOT NULL,
    path TEXT NOT NULL,
    kind TEXT NOT NULL,
    item_id TEXT NOT NULL,
    sha256 TEXT NOT NULL,
    refused_sha256 TEXT NOT NULL DEFAULT '',
    refused_reason TEXT NOT NULL DEFAULT '',
    synced_at BIGINT NOT NULL,
    PRIMARY KEY (folder, path)
);
INSERT INTO library_fs_by_folder
    (folder, path, kind, item_id, sha256, refused_sha256, refused_reason, synced_at)
    SELECT '', path, kind, item_id, sha256, refused_sha256, refused_reason, synced_at
    FROM library_fs;
DROP TABLE library_fs;
ALTER TABLE library_fs_by_folder RENAME TO library_fs;
CREATE INDEX library_fs_item ON library_fs (folder, kind, item_id);
