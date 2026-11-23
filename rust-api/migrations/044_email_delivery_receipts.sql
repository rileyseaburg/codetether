-- Retain delivery identity independently of task/session retention. No message
-- body or sender is copied here, and deleting a task must not allow replay.
CREATE TABLE IF NOT EXISTS email_delivery_receipts (
    task_id TEXT PRIMARY KEY,
    tenant_id TEXT NOT NULL,
    session_id TEXT NOT NULL,
    workspace_id TEXT NOT NULL,
    received_at TIMESTAMPTZ NOT NULL
);
CREATE INDEX IF NOT EXISTS idx_email_delivery_receipts_tenant
    ON email_delivery_receipts(tenant_id, received_at);

-- Preserve deduplication for tasks created before receipts were introduced.
INSERT INTO email_delivery_receipts(task_id, tenant_id, session_id, workspace_id, received_at)
SELECT id, tenant_id, metadata->>'resume_session_id', workspace_id, COALESCE(created_at, NOW())
FROM tasks
WHERE metadata->>'source' = 'email_reply'
  AND id LIKE 'email-%'
  AND tenant_id IS NOT NULL AND workspace_id IS NOT NULL
  AND COALESCE(metadata->>'resume_session_id', '') <> ''
ON CONFLICT (task_id) DO NOTHING;
