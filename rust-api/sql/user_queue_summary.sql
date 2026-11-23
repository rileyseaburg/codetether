-- One statement gives counters, limits and bounded run lists the same snapshot.
WITH owned AS MATERIALIZED (
    SELECT r.id, r.task_id, r.status, r.priority, r.started_at, r.created_at,
        r.completed_at, r.runtime_seconds, r.notification_status, r.result_summary,
        COALESCE(NULLIF(t.title, ''), 'Untitled') AS title
    FROM task_runs r
    JOIN tasks t ON t.id = r.task_id AND t.tenant_id = r.tenant_id
    WHERE r.tenant_id = $1 AND r.user_id = $2
), counts AS (
    SELECT COUNT(*) FILTER (WHERE status = 'queued') AS queued,
        COUNT(*) FILTER (WHERE status = 'running') AS running,
        COUNT(*) FILTER (WHERE status = 'needs_input') AS needs_input,
        COUNT(*) FILTER (WHERE status = 'completed' AND created_at > NOW() - INTERVAL '24 hours') AS completed_24h,
        COUNT(*) FILTER (WHERE status = 'failed' AND created_at > NOW() - INTERVAL '24 hours') AS failed_24h,
        COUNT(*) FILTER (WHERE created_at > NOW() - INTERVAL '30 days') AS total_this_month
    FROM owned
), active AS (
    SELECT id, task_id, title, status, priority, started_at, created_at,
        runtime_seconds, notification_status
    FROM owned WHERE status IN ('queued', 'running', 'needs_input')
    ORDER BY CASE status WHEN 'running' THEN 0 WHEN 'needs_input' THEN 1 ELSE 2 END,
        priority DESC, created_at ASC, id
    LIMIT 20
), recent AS (
    SELECT id, task_id, title, status, completed_at, runtime_seconds,
        notification_status, result_summary
    FROM owned
    WHERE status IN ('completed', 'failed') AND created_at > NOW() - INTERVAL '24 hours'
    ORDER BY completed_at DESC NULLS LAST, id LIMIT 10
), limits AS (
    SELECT jsonb_build_object(
        'concurrency_limit', COALESCE(concurrency_limit, 1),
        'tasks_limit', COALESCE(tasks_limit, 10),
        'tasks_used', COALESCE(tasks_used_this_month, 0),
        'max_runtime_seconds', COALESCE(max_runtime_seconds, 600),
        'tier', COALESCE(tier_id, 'free')
    ) AS value FROM users WHERE id = $2 AND tenant_id = $1
)
SELECT jsonb_build_object(
    'queue', (SELECT to_jsonb(counts) FROM counts),
    'limits', COALESCE((SELECT value FROM limits),
        '{"concurrency_limit":1,"tasks_limit":10,"tasks_used":0,"max_runtime_seconds":600,"tier":"free"}'::jsonb),
    'active_runs', COALESCE((SELECT jsonb_agg(to_jsonb(active)) FROM active), '[]'::jsonb),
    'recent_runs', COALESCE((SELECT jsonb_agg(to_jsonb(recent)) FROM recent), '[]'::jsonb)
)
