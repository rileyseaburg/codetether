-- $1 verified nonempty tenant ID, $2 execution ID.
SELECT to_jsonb(task) FROM tasks AS task
WHERE task.tenant_id = $1 AND $1 <> '' AND task.id = $2
