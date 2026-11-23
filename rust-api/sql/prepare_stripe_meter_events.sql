WITH candidates AS MATERIALIZED (
    SELECT u.id,u.cost_micro_cents,u.created_at
    FROM token_usage u
    WHERE u.tenant_id=$1 AND u.stripe_reported=FALSE AND u.cost_micro_cents>0
      AND NOT EXISTS (SELECT 1 FROM stripe_meter_outbox o WHERE o.usage_id=u.id)
    ORDER BY u.created_at,u.id LIMIT $5::integer
), inserted AS (
    INSERT INTO stripe_meter_outbox(usage_id,tenant_id,customer_id,event_name,micro_cents,event_timestamp,state)
    SELECT id,$1,$2,$3,cost_micro_cents,floor(extract(epoch FROM created_at))::bigint,
           CASE WHEN created_at < $4::timestamptz - INTERVAL '35 days'
                  OR created_at > $4::timestamptz + INTERVAL '5 minutes'
                THEN 'reconcile' ELSE 'prepared' END
    FROM candidates
    ON CONFLICT (usage_id) DO NOTHING RETURNING id
)
SELECT jsonb_build_object('count',count(*)) FROM inserted
