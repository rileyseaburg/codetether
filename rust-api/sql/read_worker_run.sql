-- One statement gives a consistent task/run snapshot. Never expose task metadata,
-- provider credentials, or a run belonging to another worker/tenant.
SELECT jsonb_build_object(
    'task_id', t.id, 'task_status', t.status, 'result', t.result, 'error', t.error,
    'run_id', r.id, 'status', r.status, 'tenant_id', r.tenant_id,
    'lease_owner', r.lease_owner, 'lease_expires_at', r.lease_expires_at,
    'last_heartbeat_at', r.last_heartbeat_at, 'checkpoint', r.checkpoint,
    'checkpoint_seq', COALESCE(r.checkpoint_seq, 0), 'checkpoint_at', r.checkpoint_at,
    'started_at', r.started_at, 'completed_at', r.completed_at,
    'execution_deadline', r.started_at+make_interval(secs=>COALESCE(r.task_timeout_seconds,600)),
    'resume_attempt', COALESCE(r.resume_attempt, 0)
)
FROM tasks t
JOIN workers w ON w.worker_id=t.worker_id AND w.tenant_id=t.tenant_id
JOIN LATERAL (
    SELECT candidate.* FROM task_runs candidate
    WHERE candidate.task_id=t.id AND candidate.tenant_id=t.tenant_id
        AND candidate.lease_owner=w.worker_id
    ORDER BY candidate.created_at DESC NULLS LAST, candidate.id DESC LIMIT 1
) r ON TRUE
WHERE t.id=$1 AND t.tenant_id=$2 AND w.worker_id=$3 AND w.status='active'
