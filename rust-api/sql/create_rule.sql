WITH created AS (
 INSERT INTO agent_rules
 (id,tenant_id,user_id,name,description,trigger_type,trigger_config,action,
  enabled,cooldown_seconds,next_run_at,created_at,updated_at)
 VALUES ($1,$2,$3,$4,COALESCE($5,''),$6,$7::jsonb,$8::jsonb,
  COALESCE($9::boolean,true),COALESCE($10::integer,300),$11::timestamptz,$12::timestamptz,$12::timestamptz)
 RETURNING *
) SELECT to_jsonb(created) FROM created
