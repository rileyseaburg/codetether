CREATE TABLE IF NOT EXISTS password_reset_deliveries (
    id TEXT PRIMARY KEY,
    user_id TEXT NOT NULL REFERENCES users(id) ON DELETE CASCADE,
    recipient TEXT NOT NULL CHECK (length(recipient) BETWEEN 3 AND 254),
    token_sha256 TEXT NOT NULL CHECK (token_sha256 ~ '^[0-9a-f]{64}$'),
    expires_at TIMESTAMPTZ NOT NULL,
    phase TEXT NOT NULL DEFAULT 'queued' CHECK (phase IN ('queued','sending','sent','superseded')),
    created_at TIMESTAMPTZ NOT NULL DEFAULT clock_timestamp(),
    updated_at TIMESTAMPTZ NOT NULL DEFAULT clock_timestamp()
);
CREATE INDEX IF NOT EXISTS password_reset_deliveries_pending_idx
    ON password_reset_deliveries(created_at,id) WHERE phase='queued';
CREATE INDEX IF NOT EXISTS password_reset_deliveries_user_idx
    ON password_reset_deliveries(user_id);
COMMENT ON COLUMN password_reset_deliveries.token_sha256 IS
    'Binds delivery to the current user reset credential without duplicating the raw token';
