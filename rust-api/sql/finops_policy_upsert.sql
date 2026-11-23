WITH input AS (SELECT $2::jsonb v), updated AS (
 INSERT INTO budget_policies(tenant_id,name,scope,scope_filter,period,soft_limit_cents,hard_limit_cents,action_on_soft,action_on_hard,webhook_url)
 SELECT $1,v->>'name',v->>'scope',v->>'scope_filter',v->>'period',(v->>'soft_limit_cents')::int,(v->>'hard_limit_cents')::int,v->>'action_on_soft',v->>'action_on_hard',v->>'webhook_url' FROM input
 ON CONFLICT(tenant_id,name) DO UPDATE SET scope=EXCLUDED.scope,scope_filter=EXCLUDED.scope_filter,period=EXCLUDED.period,soft_limit_cents=EXCLUDED.soft_limit_cents,hard_limit_cents=EXCLUDED.hard_limit_cents,action_on_soft=EXCLUDED.action_on_soft,action_on_hard=EXCLUDED.action_on_hard,webhook_url=EXCLUDED.webhook_url,updated_at=NOW()
 RETURNING id
)
SELECT jsonb_build_object('id',id,'status','created') FROM updated
