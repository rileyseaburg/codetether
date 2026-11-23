-- The caller holds the parent task and run locks and has changed the run to
-- failed. Claims for previous events must never acknowledge this failure.
UPDATE task_runs SET
    tenant_id = $2,
    notify_email = COALESCE(NULLIF(notify_email, ''), $3),
    notification_status = 'none', notification_attempts = 0,
    notification_last_error = NULL, notification_next_retry_at = NULL,
    notification_claim_id = NULL, notification_claimed_at = NULL,
    webhook_status = 'none', webhook_attempts = 0,
    webhook_last_error = NULL, webhook_next_retry_at = NULL,
    webhook_claim_id = NULL, webhook_claimed_at = NULL
WHERE id = $1 AND (tenant_id = $2 OR tenant_id IS NULL) AND status = 'failed'
