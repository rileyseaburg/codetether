-- Preserve the legacy tie-breaker when several accepted receipts share a timestamp.
ALTER TABLE forgejo_issue_inbox ADD COLUMN legacy_delivery_order TEXT;
