-- Discovery is advisory. Claim locks must recheck routing, lease and deadline.
SELECT to_jsonb(t) || jsonb_build_object('metadata',
    COALESCE(t.metadata,'{}'::jsonb) || jsonb_strip_nulls(jsonb_build_object(
        'target_agent_name',COALESCE(NULLIF(r.target_agent_name,''),t.metadata->>'target_agent_name'),
        'required_capabilities',COALESCE(NULLIF(r.required_capabilities,'null'::jsonb),t.metadata->'required_capabilities'),
        'model_ref',COALESCE(r.model_ref,t.metadata->>'model_ref'))))
FROM tasks t
JOIN tenants tenant ON tenant.id=t.tenant_id AND NOT tenant.sessions_stopped
JOIN workers w ON w.worker_id=$1 AND w.tenant_id=$2 AND w.status='active'
LEFT JOIN workspaces s ON s.id=t.workspace_id AND s.tenant_id=$2 AND s.worker_id=$1
LEFT JOIN task_runs r ON r.task_id=t.id AND r.status IN ('queued','running')
WHERE ($4::text IS NULL OR t.id=$4) AND t.tenant_id=$2 AND t.status IN ('pending','assigned','running')
  AND NOT EXISTS(SELECT 1 FROM knative_cleanup_operations c WHERE c.workspace_id=t.workspace_id AND c.tenant_id=$2 AND c.phase<>'completed')
  AND NOT EXISTS(SELECT 1 FROM workspace_watch_controls c WHERE c.workspace_id=t.workspace_id AND c.tenant_id=$2 AND NOT c.enabled)
  AND (s.id IS NOT NULL OR (t.workspace_id IS NULL AND (
      r.id IS NOT NULL
      OR EXISTS (SELECT 1 FROM dispatch_operations d WHERE d.task_id=t.id AND d.tenant_id=$2
              AND d.backend='queue' AND d.phase='queued')
      OR EXISTS (SELECT 1 FROM automation_creation_operations a WHERE a.task_id=t.id AND a.tenant_id=$2)
      OR EXISTS (SELECT 1 FROM agent_trigger_operations a WHERE a.task_id=t.id AND a.tenant_id=$2 AND a.phase='queued' AND a.status='completed'))))
  AND NOT EXISTS(SELECT 1 FROM dispatch_operations d WHERE d.task_id=t.id AND d.tenant_id=$2 AND d.backend<>'queue')
  AND (t.retry_available_at IS NULL OR t.retry_available_at <= $3::timestamptz)
  AND (t.worker_id IS NULL OR t.worker_id=$1 OR r.lease_expires_at <= $3::timestamptz)
  AND (t.metadata IS NULL OR jsonb_typeof(t.metadata)='object')
  AND COALESCE(t.metadata->>'target_worker_id','') IN ('',$1)
  AND COALESCE(NULLIF(r.target_agent_name,''),t.metadata->>'target_agent_name','') IN ('',w.name)
  AND COALESCE(NULLIF(r.required_capabilities,'null'::jsonb),
        NULLIF(t.metadata->'required_capabilities','null'::jsonb),'[]'::jsonb)
      <@ COALESCE(w.capabilities,'[]'::jsonb)
  AND ((r.id IS NULL AND t.status='pending')
       OR (r.id IS NOT NULL
           AND (r.tenant_id=$2 OR r.tenant_id IS NULL)
           AND NOT EXISTS(SELECT 1 FROM task_runs other WHERE other.task_id=t.id
                          AND other.status IN ('queued','running') AND other.id<>r.id)
           AND (r.lease_owner IS NULL OR r.lease_expires_at <= $3::timestamptz)
           AND (r.started_at IS NULL OR r.started_at+make_interval(secs=>COALESCE(r.task_timeout_seconds,600)) > $3::timestamptz)))
ORDER BY t.priority DESC NULLS LAST,
    CASE WHEN $5::boolean THEN t.created_at END ASC NULLS LAST,
    CASE WHEN NOT $5::boolean THEN t.created_at END DESC NULLS LAST,
    t.id
LIMIT 101
