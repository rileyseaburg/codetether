WITH updated AS (
 UPDATE health_checks SET name=COALESCE($3,name),description=COALESCE($4,description),
 check_config=COALESCE($5::jsonb,check_config),interval_seconds=COALESCE($6::integer,interval_seconds),
 enabled=COALESCE($7::boolean,enabled),updated_at=$8::timestamptz
 WHERE id=$1 AND tenant_id=$2 RETURNING *
) SELECT to_jsonb(updated) FROM updated
