WITH finished AS (
    UPDATE task_runs SET
        {prefix}_status = CASE WHEN $5::boolean THEN 'sent' ELSE 'failed' END,
        {prefix}_last_error = CASE WHEN $5::boolean THEN NULL ELSE 'delivery_failed' END,
        {prefix}_next_retry_at = CASE
            WHEN $5::boolean OR {prefix}_attempts >= 3 THEN NULL
            WHEN {prefix}_attempts = 1 THEN $6::timestamptz + INTERVAL '60 seconds'
            ELSE $6::timestamptz + INTERVAL '300 seconds' END,
        {prefix}_claim_id = NULL,
        {prefix}_claimed_at = NULL,
        updated_at = $6::timestamptz
    WHERE id = $2 AND tenant_id = $1
        AND {prefix}_status = 'pending' AND {prefix}_claim_id = $3
        AND {destination} = $4 AND status = $7 AND task_id = $8
        AND EXISTS (SELECT 1 FROM tasks t WHERE t.id = task_runs.task_id AND t.tenant_id = $1)
    RETURNING id
)
SELECT jsonb_build_object('id', id) FROM finished
