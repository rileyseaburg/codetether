-- $1 verified nonempty tenant ID. Return execution rows, not A2A tasks.
-- Resource-specific authorization is still applied before disclosing results.
SELECT to_jsonb(task) FROM tasks AS task
WHERE task.tenant_id = $1 AND $1 <> ''
ORDER BY task.priority DESC, task.created_at ASC, task.id ASC
