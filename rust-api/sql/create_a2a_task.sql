-- Commit new A2A messages only into an owned workspace with an active worker.
-- Duplicate tenant/message IDs never enqueue another task or overwrite content.
WITH authorized AS (
    SELECT w.id FROM workspaces w
    JOIN workers worker ON worker.worker_id=w.worker_id AND worker.tenant_id=$3
    WHERE w.id=$2 AND w.tenant_id=$3 AND worker.status='active'
    FOR SHARE OF w, worker
)
INSERT INTO tasks (id,workspace_id,tenant_id,title,prompt,agent_type,status,
                   priority,metadata,created_at,updated_at)
SELECT $1,id,$3,$4,$5,$6,'pending',$7,$8::jsonb,$9,$9 FROM authorized
ON CONFLICT (id) DO NOTHING
RETURNING id
