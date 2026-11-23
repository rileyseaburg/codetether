-- $1 run ID, $2 task ID, $3 verified tenant, $4 trusted timestamp, $5 seconds.
-- This runs inside the transaction that inserted the task.
WITH inserted AS (
 INSERT INTO task_runs(id,task_id,tenant_id,user_id,status,priority,
                       target_agent_name,model_ref,deadline_at,created_at,updated_at)
 SELECT $1,t.id,t.tenant_id,u.id,'queued',t.priority,
        t.metadata->>'target_agent_name',t.metadata->>'model_ref',
        $4::timestamptz + make_interval(secs=>$5::integer),
        $4::timestamptz,$4::timestamptz
 FROM tasks t
 LEFT JOIN users u ON u.id=t.metadata->>'user_id' AND u.tenant_id=t.tenant_id
 WHERE t.id=$2 AND t.tenant_id=$3
 RETURNING id
) SELECT to_jsonb(inserted) FROM inserted
