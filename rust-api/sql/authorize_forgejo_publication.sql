-- Current ownership, read outside the transcript snapshot before each remote call.
SELECT jsonb_build_object(
    'task',jsonb_build_object('id',t.id,'tenant_id',t.tenant_id,'workspace_id',t.workspace_id,'metadata',t.metadata,'status',t.status,'result',t.result,'error',t.error,'type','task'),
    'session',jsonb_build_object('id',s.id,'tenant_id',s.tenant_id,'workspace_id',s.workspace_id,'type','session')
)
FROM tasks t JOIN sessions s ON s.id=$3 AND s.tenant_id=$2
LEFT JOIN workspaces w ON w.id=t.workspace_id
WHERE t.id=$1 AND t.tenant_id=$2
  AND s.workspace_id IS NOT DISTINCT FROM t.workspace_id
  AND (t.workspace_id IS NULL OR w.tenant_id=$2)
  AND t.metadata->>'source'='forgejo-webhook'
  AND t.metadata->>'repo'=$4
  AND t.metadata->>'forgejo_agent_task_id'=$5
  AND t.metadata->>'session_id'=$3
