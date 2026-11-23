-- Preserve the inbox previously created lazily by Python. This is distinct
-- from review-event enrollment: native issue requests grant writer ownership.
CREATE TABLE IF NOT EXISTS forgejo_webhook_inbox (
    delivery_id TEXT PRIMARY KEY,
    event TEXT NOT NULL,
    context JSONB NOT NULL,
    api_base TEXT NOT NULL,
    state TEXT NOT NULL DEFAULT 'pending',
    plan JSONB,
    result JSONB,
    native_task_id BIGINT,
    receipt_notified BOOLEAN NOT NULL DEFAULT FALSE,
    attempts INTEGER NOT NULL DEFAULT 0,
    error_code TEXT,
    received_at TIMESTAMPTZ NOT NULL DEFAULT now(),
    updated_at TIMESTAMPTZ NOT NULL DEFAULT now(),
    next_attempt_at TIMESTAMPTZ NOT NULL DEFAULT now(),
    CHECK (state IN ('pending', 'dispatched', 'acknowledged'))
);
CREATE INDEX IF NOT EXISTS forgejo_inbox_due
    ON forgejo_webhook_inbox (next_attempt_at)
    WHERE state != 'acknowledged';
