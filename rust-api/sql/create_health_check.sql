WITH created AS (
 INSERT INTO health_checks
 (id,tenant_id,user_id,name,description,check_type,check_config,interval_seconds,enabled,next_check_at,created_at,updated_at)
 VALUES ($1,$2,$3,$4,$5,$6,$7::jsonb,$8::integer,$9::boolean,$10::timestamptz,$10::timestamptz,$10::timestamptz)
 RETURNING *
) SELECT to_jsonb(created) FROM created
