-- A join token minted to rejoin a revoked node: the join takes that node's
-- id again (its name, sessions and audit trail) instead of making a new one.
ALTER TABLE join_tokens ADD COLUMN rejoin_node TEXT;
