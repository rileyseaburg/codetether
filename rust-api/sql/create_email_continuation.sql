-- Same ten bound parameters as create_resume_task.sql. A receipt and its task
-- are one statement/transaction; a failed insert rolls back the receipt too.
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
)
INSERT INTO tasks (id, workspace_id, tenant_id, title, prompt, agent_type,
                   status, priority, metadata, created_at, updated_at)
SELECT $1, workspace_id, $4, $5, $6, $7, 'pending', $8, $9::jsonb, $10, $10 FROM receipt
ON CONFLICT (id) DO NOTHING
RETURNING id
