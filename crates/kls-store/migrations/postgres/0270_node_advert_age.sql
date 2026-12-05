-- When a node's host last detected its harnesses (HostAdvert.harnesses_probed_at_ms,
-- harnesses.md). 0: never, or an older host. The New session dialog greys out
-- a node whose advert is stale.
ALTER TABLE nodes ADD COLUMN harnesses_at BIGINT NOT NULL DEFAULT 0;
