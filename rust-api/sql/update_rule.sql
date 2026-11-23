WITH updated AS (
 UPDATE agent_rules SET name=COALESCE($3,name),description=COALESCE($4,description),
 enabled=COALESCE($5::boolean,enabled),cooldown_seconds=COALESCE($6::integer,cooldown_seconds),
 trigger_config=COALESCE($7::jsonb,trigger_config),action=COALESCE($8::jsonb,action),
 next_run_at=COALESCE($9::timestamptz,next_run_at),updated_at=CURRENT_TIMESTAMP
 WHERE id=$1 AND tenant_id=$2 RETURNING *
) SELECT to_jsonb(updated) FROM updated
