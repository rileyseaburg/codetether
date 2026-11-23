WITH claimed AS (
    UPDATE task_runs SET
        {prefix}_status = 'pending',
        {prefix}_attempts = COALESCE({prefix}_attempts, 0) + 1,
        {prefix}_claim_id = $4,
        {prefix}_claimed_at = $3::timestamptz,
        {prefix}_next_retry_at = NULL,
        updated_at = $3::timestamptz
    WHERE id = $2 AND tenant_id = $1
        AND {destination} IS NOT NULL AND {destination} <> ''
        AND status IN ('completed', 'failed', 'needs_input')
        AND COALESCE({prefix}_attempts, 0) < 3
        AND (
            {prefix}_status = 'none'
            OR ({prefix}_status = 'failed' AND {prefix}_next_retry_at <= $3::timestamptz)
            OR ({prefix}_status = 'pending'
                AND COALESCE({prefix}_claimed_at, updated_at) < $3::timestamptz - INTERVAL '5 minutes')
        )
        AND EXISTS (SELECT 1 FROM tasks t WHERE t.id = task_runs.task_id AND t.tenant_id = $1)
    RETURNING *
)
SELECT jsonb_build_object(
    'task_id', c.task_id, 'status', c.status,
    'destination', c.{destination}, 'attempt', c.{prefix}_attempts,
    'result_summary', c.result_summary, 'result_full', c.result_full,
    'last_error', c.last_error, 'runtime_seconds', c.runtime_seconds,
    'title', t.title
)
FROM claimed c JOIN tasks t ON t.id = c.task_id AND t.tenant_id = c.tenant_id
