WITH candidates AS MATERIALIZED (
    SELECT t.id AS task_id, r.id AS run_id
    FROM tasks t JOIN task_runs r ON r.task_id=t.id AND r.tenant_id=t.tenant_id
    WHERE t.tenant_id=$1 AND t.status='running' AND r.status='running'
        AND (t.worker_id IS NULL OR t.worker_id=r.lease_owner)
        AND r.started_at+make_interval(secs=>COALESCE(r.task_timeout_seconds,600)) <= $2::timestamptz
        AND NOT EXISTS (
            SELECT 1 FROM task_runs other WHERE other.task_id=t.id
                AND other.id<>r.id AND other.status IN ('queued','running')
        )
    ORDER BY t.id LIMIT $3::integer FOR UPDATE OF t SKIP LOCKED
), expired_runs AS (
    UPDATE task_runs r SET status='failed', last_error='Execution deadline exceeded',
        completed_at=$2::timestamptz, updated_at=$2::timestamptz, lease_expires_at=NULL,
        runtime_seconds=LEAST(2147483647, GREATEST(0, FLOOR(EXTRACT(EPOCH FROM ($2::timestamptz-r.started_at)))))::integer
    FROM candidates c WHERE r.id=c.run_id AND r.task_id=c.task_id AND r.tenant_id=$1
        AND r.status='running'
        AND r.started_at+make_interval(secs=>COALESCE(r.task_timeout_seconds,600)) <= $2::timestamptz
    RETURNING r.task_id
), expired_tasks AS (
    UPDATE tasks t SET status='failed', error='Execution deadline exceeded',
        completed_at=$2::timestamptz, updated_at=$2::timestamptz
    FROM expired_runs r WHERE t.id=r.task_id AND t.tenant_id=$1 AND t.status='running'
    RETURNING t.*
) SELECT to_jsonb(expired_tasks) FROM expired_tasks
