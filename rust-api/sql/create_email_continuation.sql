-- First ten parameters match create_resume_task.sql; $11 is the audit envelope.
-- Receipt, task and audit record commit together or roll back together.
WITH authorized AS (
    SELECT w.id FROM workspaces w
    JOIN sessions s ON s.workspace_id = w.id AND s.id = $2
    JOIN workers worker ON worker.worker_id = w.worker_id AND worker.tenant_id = $4
    WHERE w.id = $3 AND w.tenant_id = $4
      AND (s.tenant_id IS NULL OR s.tenant_id = $4)
    FOR SHARE OF w, s, worker
), receipt AS (
    INSERT INTO email_delivery_receipts(task_id, tenant_id, session_id, workspace_id, received_at)
    SELECT $1, $4, $2, id, $10 FROM authorized
    ON CONFLICT (task_id) DO NOTHING
    RETURNING workspace_id
), created AS (
    INSERT INTO tasks (id, workspace_id, tenant_id, title, prompt, agent_type,
                       status, priority, metadata, created_at, updated_at)
    SELECT $1, workspace_id, $4, $5, $6, $7, 'pending', $8, $9::jsonb, $10, $10 FROM receipt
    ON CONFLICT (id) DO NOTHING
    RETURNING id
)
INSERT INTO inbound_emails(id, from_email, to_email, subject, body_text,
    session_id, workspace_id, task_id, status, metadata, received_at, processed_at, tenant_id)
SELECT id, $11::jsonb->>'from', $11::jsonb->>'to', $11::jsonb->>'subject', $11::jsonb->>'text',
    $2, $3, id, 'processed', jsonb_build_object('source','authenticated_email','delivery_id',$9::jsonb->>'delivery_id'), $10, $10, $4
FROM created
RETURNING task_id
