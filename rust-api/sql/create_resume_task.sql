-- $1 task ID, $2 session, $3 workspace, $4 tenant, $5 title, $6 prompt,
-- $7 agent type, $8 priority, $9 metadata JSON, $10 creation timestamp.
WITH authorized AS (
    SELECT w.id FROM workspaces w
    JOIN sessions s ON s.workspace_id = w.id AND s.id = $2
    JOIN workers worker ON worker.worker_id = w.worker_id AND worker.tenant_id = $4
    WHERE w.id = $3 AND w.tenant_id = $4
      AND (s.tenant_id IS NULL OR s.tenant_id = $4)
    FOR SHARE OF w, s, worker
)
INSERT INTO tasks (id, workspace_id, tenant_id, title, prompt, agent_type,
                   status, priority, metadata, created_at, updated_at)
SELECT $1, id, $4, $5, $6, $7, 'pending', $8, $9::jsonb, $10, $10 FROM authorized
ON CONFLICT (id) DO NOTHING
RETURNING id
