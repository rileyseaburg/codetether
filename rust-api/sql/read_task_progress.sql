SELECT jsonb_build_object(
    'task_id',task_id,
    'run_id',id,
    'status',status,
    'progress_pct',task_progress->'progress_pct',
    'status_message',task_progress->'status_message',
    'checkpoint',COALESCE(NULLIF(checkpoint,'null'::jsonb),task_progress->'checkpoint'),
    'checkpoint_seq',COALESCE(checkpoint_seq,0),
    'last_heartbeat_at',last_heartbeat_at,
    'worker_id',COALESCE(lease_owner,task_progress->>'worker_id'),
    'runner_metadata',task_progress->'runner_metadata'
)
FROM task_runs
WHERE task_id=$1 AND tenant_id=$2
ORDER BY created_at DESC,id DESC
LIMIT 1
