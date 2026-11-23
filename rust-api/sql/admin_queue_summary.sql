-- Global operations data: caller must pass OPA admin:access before this query.
WITH queue AS (
    SELECT COUNT(*) FILTER (WHERE status = 'queued') AS queued,
        COUNT(*) FILTER (WHERE status = 'running') AS running,
        COUNT(*) FILTER (WHERE status = 'needs_input') AS needs_input,
        COALESCE(AVG(runtime_seconds) FILTER (WHERE status = 'completed' AND created_at > NOW() - INTERVAL '24 hours'), 0) AS avg_runtime_seconds,
        COUNT(DISTINCT user_id) FILTER (WHERE status = 'running') AS users_with_running_tasks,
        COUNT(*) FILTER (WHERE status = 'completed' AND created_at > NOW() - INTERVAL '24 hours') AS completed_24h,
        COUNT(*) FILTER (WHERE status = 'failed' AND created_at > NOW() - INTERVAL '24 hours') AS failed_24h,
        COALESCE(ROUND(AVG(EXTRACT(EPOCH FROM (NOW() - created_at))) FILTER (WHERE status = 'queued'), 1), 0) AS avg_wait_seconds,
        COALESCE(TRUNC(MAX(EXTRACT(EPOCH FROM (NOW() - created_at))) FILTER (WHERE status = 'queued'))::bigint, 0) AS max_wait_seconds
    FROM task_runs
), notifications AS (
    SELECT COUNT(*) FILTER (WHERE notification_status = 'failed' AND notification_next_retry_at <= NOW()) AS email_failed_ready,
        COUNT(*) FILTER (WHERE notification_status = 'pending' AND updated_at < NOW() - INTERVAL '5 minutes') AS email_pending_stuck,
        COUNT(*) FILTER (WHERE webhook_status = 'failed' AND webhook_next_retry_at <= NOW()) AS webhook_failed_ready,
        COUNT(*) FILTER (WHERE webhook_status = 'pending' AND updated_at < NOW() - INTERVAL '5 minutes') AS webhook_pending_stuck,
        COUNT(*) FILTER (WHERE notification_status = 'sent') AS emails_sent_24h,
        COUNT(*) FILTER (WHERE webhook_status = 'sent') AS webhooks_sent_24h
    FROM task_runs WHERE created_at > NOW() - INTERVAL '24 hours'
), workers AS (
    SELECT COUNT(*) FILTER (WHERE status = 'active') AS active_pools,
        COALESCE(SUM(max_concurrent_tasks) FILTER (WHERE status = 'active'), 0) AS total_capacity,
        COALESCE(SUM(current_tasks) FILTER (WHERE status = 'active'), 0) AS current_load,
        MAX(last_heartbeat) AS last_heartbeat
    FROM hosted_workers
)
SELECT jsonb_build_object(
    'queue', (SELECT to_jsonb(queue) FROM queue),
    'notifications', (SELECT to_jsonb(notifications) FROM notifications),
    'workers', (SELECT to_jsonb(workers) FROM workers)
)
