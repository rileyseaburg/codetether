-- $1 verified session, $2 verified workspace, $3 verified tenant.
SELECT w.id AS workspace_id, w.tenant_id, w.path, w.worker_id, w.agent_port,
       worker.tenant_id AS worker_tenant_id
FROM workspaces w
JOIN sessions s ON s.workspace_id = w.id AND s.id = $1
LEFT JOIN workers worker ON worker.worker_id = w.worker_id
WHERE w.id = $2 AND w.tenant_id = $3
  AND (s.tenant_id IS NULL OR s.tenant_id = $3)
FOR SHARE OF w, s
