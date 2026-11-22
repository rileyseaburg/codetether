INSERT INTO agent_definitions (id,name,description,mode,native,hidden,model,temperature,top_p,max_steps,system_prompt,worker_id,tenant_id,created_at,updated_at)
SELECT id,name,description,COALESCE(mode,'primary'),COALESCE(native,false),COALESCE(hidden,false),model,temperature,top_p,max_steps,system_prompt,$1,$2,$4::timestamptz,$4::timestamptz
FROM jsonb_to_recordset($3::jsonb) AS agent(id text,name text,description text,mode text,native boolean,hidden boolean,model text,temperature real,top_p real,max_steps integer,system_prompt text)
ON CONFLICT (worker_id,name) DO UPDATE SET description=EXCLUDED.description,mode=EXCLUDED.mode,
    hidden=EXCLUDED.hidden,model=EXCLUDED.model,temperature=EXCLUDED.temperature,top_p=EXCLUDED.top_p,
    max_steps=EXCLUDED.max_steps,system_prompt=EXCLUDED.system_prompt,updated_at=EXCLUDED.updated_at
WHERE agent_definitions.tenant_id=EXCLUDED.tenant_id
RETURNING id
