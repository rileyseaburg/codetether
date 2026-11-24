SELECT jsonb_build_object(
    'id', r.id, 'task_id', r.task_id, 'user_id', r.user_id,
    'template_id', r.template_id, 'automation_id', r.automation_id,
    'status', r.status, 'priority', r.priority, 'attempts', r.attempts,
    'max_attempts', r.max_attempts, 'last_error', r.last_error,
    'started_at', r.started_at, 'completed_at', r.completed_at,
    'runtime_seconds', r.runtime_seconds, 'result_summary', r.result_summary,
    'result_full', r.result_full, 'notify_email', r.notify_email,
    'notify_webhook_url', r.notify_webhook_url,
    'created_at', r.created_at, 'updated_at', r.updated_at,
    'model_ref', r.model_ref, 'target_agent_name', r.target_agent_name,
    'required_capabilities', r.required_capabilities, 'deadline_at', r.deadline_at,
    'routing_failed_at', r.routing_failed_at, 'routing_failure_reason', r.routing_failure_reason
)
FROM task_runs r
JOIN tasks t ON t.id = r.task_id AND t.tenant_id = r.tenant_id
WHERE r.tenant_id = $1 AND r.user_id = $2 AND r.id = $3
