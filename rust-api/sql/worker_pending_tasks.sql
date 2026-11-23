-- Discovery is not a lease. Return fresh workspace tasks and native global
-- queue dispatches and automation-created runs. Broker dispatches remain outside ordinary queue discovery.
SELECT to_jsonb(t)
FROM tasks t
JOIN workers w ON w.worker_id=$1 AND w.tenant_id=$2 AND w.status='active'
LEFT JOIN workspaces s ON s.id=t.workspace_id AND s.tenant_id=$2 AND s.worker_id=$1
WHERE t.tenant_id=$2 AND t.status='pending'
  AND NOT EXISTS(SELECT 1 FROM knative_cleanup_operations c WHERE c.workspace_id=t.workspace_id AND c.tenant_id=$2 AND c.phase<>'completed')
  AND NOT EXISTS(SELECT 1 FROM workspace_watch_controls c WHERE c.workspace_id=t.workspace_id AND c.tenant_id=$2 AND NOT c.enabled)
  AND (s.id IS NOT NULL OR (t.workspace_id IS NULL AND (
      EXISTS (SELECT 1 FROM dispatch_operations d WHERE d.task_id=t.id AND d.tenant_id=$2
              AND d.backend='queue' AND d.phase='queued')
      OR EXISTS (SELECT 1 FROM automation_creation_operations a WHERE a.task_id=t.id AND a.tenant_id=$2)
            OR EXISTS (SELECT 1 FROM agent_trigger_operations a WHERE a.task_id=t.id AND a.tenant_id=$2 AND a.phase='queued' AND a.status='completed'))))
  AND (t.retry_available_at IS NULL OR t.retry_available_at <= $3::timestamptz)
  AND (t.worker_id IS NULL OR t.worker_id=$1)
  AND (t.metadata IS NULL OR jsonb_typeof(t.metadata)='object')
  AND COALESCE(t.metadata->>'target_worker_id','') IN ('',$1)
  AND COALESCE(t.metadata->>'target_agent_name','') IN ('',w.name)
  AND (t.metadata->'required_capabilities' IS NULL
       OR (jsonb_typeof(t.metadata->'required_capabilities')='array'
           AND t.metadata->'required_capabilities' <@ COALESCE(w.capabilities,'[]'::jsonb)))
  AND (NOT EXISTS (SELECT 1 FROM task_runs r WHERE r.task_id=t.id AND r.status IN ('queued','running'))
       OR ((EXISTS (SELECT 1 FROM dispatch_operations d WHERE d.task_id=t.id AND d.tenant_id=$2 AND d.backend='queue' AND d.phase='queued')
            OR EXISTS (SELECT 1 FROM automation_creation_operations a WHERE a.task_id=t.id AND a.tenant_id=$2)
            OR EXISTS (SELECT 1 FROM agent_trigger_operations a WHERE a.task_id=t.id AND a.tenant_id=$2 AND a.phase='queued' AND a.status='completed'))
           AND EXISTS (SELECT 1 FROM task_runs r WHERE r.task_id=t.id AND r.tenant_id=$2 AND r.status='queued')
           AND NOT EXISTS (SELECT 1 FROM task_runs r WHERE r.task_id=t.id AND r.status='running')))
ORDER BY t.priority DESC, t.created_at, t.id
LIMIT 101
