-- Rust owns task-run notification discovery, claims, and receipts. The legacy
-- functions allow writes without a tenant or claim token and must not remain
-- callable alongside the native scheduler. Preserve all run data and attempts.
DROP FUNCTION IF EXISTS get_pending_notification_retries(INTEGER);
DROP FUNCTION IF EXISTS claim_notification_for_send(TEXT, INTEGER);
DROP FUNCTION IF EXISTS mark_notification_sent(TEXT);
DROP FUNCTION IF EXISTS mark_notification_failed(TEXT, TEXT, INTEGER);
DROP FUNCTION IF EXISTS claim_webhook_for_send(TEXT, INTEGER);
DROP FUNCTION IF EXISTS mark_webhook_sent(TEXT);
DROP FUNCTION IF EXISTS mark_webhook_failed(TEXT, TEXT, INTEGER);
