SELECT jsonb_build_object(
    'task',to_jsonb(t),'run_id',r.id,'lease_expires_at',r.lease_expires_at,
    'execution_deadline',r.started_at+make_interval(secs=>COALESCE(r.task_timeout_seconds,600))
)
FROM tasks t
JOIN workers w ON w.worker_id=t.worker_id AND w.tenant_id=t.tenant_id
JOIN task_runs r ON r.task_id=t.id AND r.tenant_id=t.tenant_id AND r.lease_owner=w.worker_id
WHERE t.id=$1 AND t.tenant_id=$2 AND w.worker_id=$3 AND r.id=$4
    AND w.status='active' AND t.status='running' AND r.status='running'
    AND r.lease_expires_at > $5::timestamptz
    AND r.started_at+make_interval(secs=>COALESCE(r.task_timeout_seconds,600)) > $5::timestamptz
    AND (t.workspace_id IS NULL OR t.workspace_id IN ('global','__pending__')
        OR EXISTS (SELECT 1 FROM workspaces s WHERE s.id=t.workspace_id AND s.tenant_id=t.tenant_id
            AND (s.worker_id=w.worker_id OR t.agent_type='clone_repo')))
    AND NOT EXISTS (SELECT 1 FROM task_runs other WHERE other.task_id=t.id AND other.id<>r.id
        AND other.status IN ('queued','running'))
FOR SHARE OF t,w,r
