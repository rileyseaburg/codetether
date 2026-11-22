WITH created AS (
    INSERT INTO tasks(id,workspace_id,tenant_id,title,prompt,agent_type,status,priority,metadata,created_at,updated_at)
    VALUES ($1,$2,$3,$4,$5,$6,'pending',$7::integer,$8::jsonb,$9::timestamptz,$9::timestamptz)
    ON CONFLICT(id) DO NOTHING RETURNING *
) SELECT to_jsonb(created) FROM created
