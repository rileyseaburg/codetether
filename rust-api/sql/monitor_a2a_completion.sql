-- Invoked only after a fenced completion, before its transaction commits.
-- Keep the public A2A text artifact intact, using bounded monitoring chunks.
WITH source AS (
    SELECT id,tenant_id,workspace_id,result,metadata,created_at,
        CASE WHEN octet_length(result)<=64000 THEN 1
             ELSE (char_length(result)+15999)/16000 END AS pieces
    FROM tasks WHERE id=$1 AND tenant_id=$2 AND status='completed'
        AND metadata->>'source'='a2a' AND result IS NOT NULL
), inserted AS (
    INSERT INTO monitor_messages(id,tenant_id,timestamp,type,agent_name,content,
                                 metadata,response_time)
    SELECT 'a2a-output-'||s.id||'-'||$3||'-'||piece,s.tenant_id,$5::timestamptz,
        'agent','CodeTether A2A',
        CASE WHEN pieces=1 THEN result ELSE substring(result FROM (piece-1)*16000+1 FOR 16000) END,
        jsonb_build_object('source','a2a','task_id',s.id,'workspace_id',workspace_id,
            'run_id',$3::text,'worker_id',$4::text,
            'message_id',metadata->'a2a_request'->'message'->>'messageId',
            'part_index',piece,'part_count',pieces),
        CASE WHEN piece=pieces THEN
            GREATEST(0,EXTRACT(EPOCH FROM ($5::timestamptz-created_at))*1000)::real
            ELSE NULL END
    FROM source s CROSS JOIN LATERAL generate_series(1,pieces) piece
    ORDER BY piece
    RETURNING id
)
SELECT jsonb_build_object('messages',count(*)) FROM inserted
