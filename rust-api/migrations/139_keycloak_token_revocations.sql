CREATE TABLE IF NOT EXISTS keycloak_token_revocations (
    token_digest TEXT PRIMARY KEY CHECK (token_digest ~ '^[0-9a-f]{64}$'),
    revoked_at TIMESTAMPTZ NOT NULL DEFAULT clock_timestamp()
);
COMMENT ON TABLE keycloak_token_revocations IS 'Native API denylist of SHA-256 access-token digests. No bearer secrets. Retain entries until verified expiry-aware cleanup is implemented.';
