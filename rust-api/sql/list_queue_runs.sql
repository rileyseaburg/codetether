SELECT jsonb_build_object(
    'id', r.id, 'task_id', r.task_id, 'status', r.status,
    'priority', r.priority, 'attempts', r.attempts,
    'started_at', r.started_at, 'completed_at', r.completed_at,
    'runtime_seconds', r.runtime_seconds, 'result_summary', r.result_summary,
    'notify_email', r.notify_email, 'created_at', r.created_at,
    'model_ref', r.model_ref, 'target_agent_name', r.target_agent_name,
    'required_capabilities', r.required_capabilities, 'deadline_at', r.deadline_at,
    'routing_failed_at', r.routing_failed_at, 'routing_failure_reason', r.routing_failure_reason
)
FROM task_runs r
JOIN tasks t ON t.id = r.task_id AND t.tenant_id = r.tenant_id
WHERE r.tenant_id = $1 AND r.user_id = $2
    AND ($3::text IS NULL OR r.status = $3)
ORDER BY r.created_at DESC, r.id
LIMIT $4::integer
