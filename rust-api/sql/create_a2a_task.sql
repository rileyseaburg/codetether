-- New tasks, monitored-agent registration, input logs and their event-trigger
-- records commit together. A duplicate message ID creates none of them.
WITH tenant_owner AS MATERIALIZED (
    SELECT id FROM tenants WHERE id=$3 FOR UPDATE
), authorized AS (
    SELECT w.id FROM workspaces w
    JOIN tenant_owner owner ON owner.id=w.tenant_id
    JOIN workers worker ON worker.worker_id=w.worker_id AND worker.tenant_id=$3
    WHERE w.id=$2 AND w.tenant_id=$3 AND worker.status='active'
    AND ($10::text IS NULL OR EXISTS (
        SELECT 1 FROM tasks root WHERE root.id=$10 AND root.tenant_id=$3
        AND root.workspace_id=$2 AND COALESCE(root.a2a_context_id,root.id)=root.id
    ))
    FOR SHARE OF w, worker
), created AS (
    INSERT INTO tasks (id,workspace_id,tenant_id,title,prompt,agent_type,status,
                       priority,metadata,created_at,updated_at,a2a_context_id,a2a_input_text)
    SELECT $1,id,$3,$4,$5,$6,'pending',$7,$8::jsonb,$9,$9,COALESCE($10,$1),$11 FROM authorized
    ON CONFLICT (id) DO NOTHING
    RETURNING id,tenant_id,workspace_id,prompt,metadata,created_at
), registered AS (
    INSERT INTO monitor_agents(tenant_id,id,name,status,last_seen)
    SELECT tenant_id,'codetether-a2a','CodeTether A2A','active',created_at FROM created
    ON CONFLICT (tenant_id,id) DO NOTHING
    RETURNING id
), chunks AS (
    SELECT c.*, piece,
        CASE WHEN octet_length(prompt)<=64000 THEN 1
             ELSE (char_length(prompt)+15999)/16000 END AS pieces
    FROM created c
    CROSS JOIN LATERAL generate_series(1,
        CASE WHEN octet_length(prompt)<=64000 THEN 1
             ELSE (char_length(prompt)+15999)/16000 END) piece
), monitored AS (
    INSERT INTO monitor_messages(id,tenant_id,timestamp,type,agent_name,content,metadata)
    SELECT 'a2a-input-'||c.id||'-'||piece,c.tenant_id,c.created_at,'human','External Client',
        CASE WHEN pieces=1 THEN prompt ELSE substring(prompt FROM (piece-1)*16000+1 FOR 16000) END,
        jsonb_build_object('source','a2a','task_id',c.id,'workspace_id',workspace_id,
            'message_id',metadata->'a2a_request'->'message'->>'messageId',
            'part_index',piece,'part_count',pieces)
    FROM chunks c CROSS JOIN (SELECT count(*) AS ready FROM registered) initialized
    WHERE initialized.ready>=0
    ORDER BY piece
    RETURNING id
)
SELECT id FROM created
