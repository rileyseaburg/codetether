WITH finished AS (
    UPDATE task_runs SET status=$6, result_summary=$7, last_error=$8,
        completed_at=$5::timestamptz, updated_at=$5::timestamptz,
        runtime_seconds=LEAST(2147483647, GREATEST(0, FLOOR(EXTRACT(EPOCH FROM ($5::timestamptz-started_at)))))::integer,
        lease_expires_at=NULL
    WHERE id=$1 AND task_id=$2 AND tenant_id=$3 AND lease_owner=$4
        AND status='running'
        AND (($9::boolean AND $6='cancelled') OR (lease_expires_at > $5::timestamptz
            AND started_at+make_interval(secs=>COALESCE(task_timeout_seconds,600)) > $5::timestamptz))
        AND NOT EXISTS (SELECT 1 FROM task_runs other WHERE other.task_id=$2
            AND other.id<>$1 AND other.status IN ('queued','running','needs_input'))
    RETURNING id AS run_id, task_id, tenant_id, status, completed_at, runtime_seconds
) SELECT to_jsonb(finished) FROM finished
