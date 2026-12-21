-- Resume discovery only: snapshots confer no execution or renewal authority.
SELECT jsonb_build_object(
    'task_id',t.id,'task_status',t.status,'run_id',r.id,'status',r.status,
    'lease_owner',r.lease_owner,'lease_expires_at',r.lease_expires_at,
    'last_heartbeat_at',r.last_heartbeat_at,'checkpoint',r.checkpoint,
    'checkpoint_seq',COALESCE(r.checkpoint_seq,0),'checkpoint_at',r.checkpoint_at,
    'execution_deadline',r.started_at+make_interval(secs=>COALESCE(r.task_timeout_seconds,600)),
    'resume_attempt',COALESCE(r.resume_attempt,0),
    'cancellation_request', (SELECT jsonb_build_object('id',c.id,'requested_at',c.requested_at,
        'resume_attempt',c.resume_attempt, 'stop_worker',tenant.sessions_stopped)
        FROM execution_cancellation_requests c
        WHERE c.tenant_id=t.tenant_id AND c.task_id=t.id AND c.run_id=r.id
          AND c.worker_id=w.worker_id AND c.resume_attempt=COALESCE(r.resume_attempt,0)
          AND c.acknowledged_at IS NULL)
)
FROM tasks t
JOIN tenants tenant ON tenant.id=t.tenant_id
JOIN workers w ON w.worker_id=t.worker_id AND w.tenant_id=t.tenant_id AND w.status='active'
JOIN task_runs r ON r.task_id=t.id AND r.tenant_id=t.tenant_id AND r.lease_owner=w.worker_id
WHERE t.tenant_id=$1 AND w.worker_id=$2 AND t.status='running' AND r.status='running'
    AND t.id > $3
    AND NOT EXISTS (SELECT 1 FROM task_runs other
        WHERE other.task_id=t.id AND other.id<>r.id AND other.status IN ('queued','running'))
ORDER BY t.id
LIMIT 101
