-- The library on disk (kls-core library_fs): one row per file under
-- <data>/library, with the hash last synced between the file and the item
-- it holds. A hash the validators refused is kept so it is not retried
-- until the file changes again.
CREATE TABLE library_fs (
    path TEXT PRIMARY KEY,
    kind TEXT NOT NULL,
    item_id TEXT NOT NULL,
    sha256 TEXT NOT NULL,
    refused_sha256 TEXT NOT NULL DEFAULT '',
    synced_at BIGINT NOT NULL
);
CREATE INDEX library_fs_item ON library_fs (kind, item_id);
