WITH stale AS (
    SELECT i.id,
           CASE
               WHEN i.task_id IS NULL OR i.task_id = ''
                   THEN 'No task dispatched before server restart'
               WHEN t.id IS NULL THEN 'Task not found after restart'
               ELSE 'Task status: ' || COALESCE(t.status, 'unknown')
           END AS error
    FROM perpetual_loop_iterations i
    JOIN perpetual_loops l ON l.id = i.loop_id
    LEFT JOIN tasks t ON t.id = i.task_id AND t.tenant_id = l.tenant_id
    WHERE l.tenant_id = $1
      AND i.completed_at IS NULL
      AND i.started_at < $2::timestamptz - interval '10 minutes'
      AND (i.task_id IS NULL OR i.task_id = '' OR t.id IS NULL
           OR t.status IS NULL
           OR t.status NOT IN ('pending', 'queued', 'running', 'completed', 'failed'))
    ORDER BY i.id
    LIMIT $3::integer
    FOR UPDATE OF i SKIP LOCKED
    FOR SHARE OF l SKIP LOCKED
), changed AS (
    UPDATE perpetual_loop_iterations i
    SET completed_at = $2::timestamptz,
        output_state = jsonb_build_object('error', stale.error)
    FROM stale
    WHERE i.id = stale.id AND i.completed_at IS NULL
    RETURNING i.id
)
SELECT to_jsonb(changed) FROM changed
