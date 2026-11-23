-- Native notification receipts must identify the exact claimed attempt.
-- Separate lease timestamps prevent unrelated run updates extending a send lease.
ALTER TABLE task_runs
    ADD COLUMN IF NOT EXISTS notification_claim_id TEXT,
    ADD COLUMN IF NOT EXISTS notification_claimed_at TIMESTAMPTZ,
    ADD COLUMN IF NOT EXISTS webhook_claim_id TEXT,
    ADD COLUMN IF NOT EXISTS webhook_claimed_at TIMESTAMPTZ;
