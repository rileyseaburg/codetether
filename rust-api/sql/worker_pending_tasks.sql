-- Discovery is not a lease. Only fresh pending tasks without active runs are
-- returned; run reconciliation and reclaims use the existing run/claim APIs.
SELECT to_jsonb(t)
FROM tasks t
JOIN workers w ON w.worker_id=$1 AND w.tenant_id=$2 AND w.status='active'
JOIN workspaces s ON s.id=t.workspace_id AND s.tenant_id=$2 AND s.worker_id=$1
WHERE t.tenant_id=$2 AND t.status='pending'
  AND (t.retry_available_at IS NULL OR t.retry_available_at <= $3::timestamptz)
  AND (t.worker_id IS NULL OR t.worker_id=$1)
  AND (t.metadata IS NULL OR jsonb_typeof(t.metadata)='object')
  AND COALESCE(t.metadata->>'target_worker_id','') IN ('',$1)
  AND COALESCE(t.metadata->>'target_agent_name','') IN ('',w.name)
  AND (t.metadata->'required_capabilities' IS NULL
       OR (jsonb_typeof(t.metadata->'required_capabilities')='array'
           AND t.metadata->'required_capabilities' <@ COALESCE(w.capabilities,'[]'::jsonb)))
  AND NOT EXISTS (SELECT 1 FROM task_runs r WHERE r.task_id=t.id AND r.status IN ('queued','running'))
ORDER BY t.priority DESC, t.created_at, t.id
LIMIT 101
