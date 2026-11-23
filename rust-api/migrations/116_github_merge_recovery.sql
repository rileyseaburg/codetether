-- Rotate unresolved merge reads without ever renewing a send capability.
ALTER TABLE github_merge_intents ADD COLUMN last_recovery_at TIMESTAMPTZ;
