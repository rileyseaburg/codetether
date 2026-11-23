SELECT jsonb_build_object(
    'run_id',r.id,'task_id',r.task_id,'last_heartbeat_at',r.last_heartbeat_at,
    'progress',r.task_progress,'worker_id',r.lease_owner
)
FROM task_runs r
JOIN tasks t ON t.id=r.task_id AND t.tenant_id=r.tenant_id
WHERE r.tenant_id=$1 AND r.status='running'
    AND r.last_heartbeat_at IS NOT NULL
    AND r.last_heartbeat_at < $2::timestamptz-make_interval(secs=>$3::integer)
    AND r.id > $4
ORDER BY r.id
LIMIT $5::integer
FOR SHARE OF t,r
