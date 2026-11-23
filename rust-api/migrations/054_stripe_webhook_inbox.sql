-- Authenticated webhook receipt is distinct from successful billing processing.
CREATE TABLE IF NOT EXISTS stripe_webhook_inbox (
    event_id TEXT PRIMARY KEY,
    event_type TEXT NOT NULL,
    payload JSONB NOT NULL,
    received_at TIMESTAMPTZ NOT NULL,
    signing_timestamp BIGINT NOT NULL,
    status TEXT NOT NULL DEFAULT 'pending' CHECK (status IN ('pending','processing','completed','failed')),
    completed_at TIMESTAMPTZ,
    CHECK (jsonb_typeof(payload) = 'object')
);
CREATE INDEX IF NOT EXISTS stripe_webhook_inbox_pending
    ON stripe_webhook_inbox(received_at,event_id) WHERE status='pending';
