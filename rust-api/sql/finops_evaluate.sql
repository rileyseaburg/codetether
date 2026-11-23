WITH spending AS MATERIALIZED (
 SELECT p.*,COALESCE((SELECT SUM(u.cost_micro_cents) FROM token_usage u WHERE u.tenant_id=p.tenant_id
 AND u.created_at>=date_trunc(CASE p.period WHEN 'daily' THEN 'day' WHEN 'weekly' THEN 'week' WHEN 'monthly' THEN 'month' ELSE NULL END,$2::timestamptz AT TIME ZONE 'UTC') AT TIME ZONE 'UTC'
 AND u.created_at<=$2::timestamptz
 AND (p.scope_filter IS NULL OR (p.scope='user' AND u.user_id=p.scope_filter) OR (p.scope='model' AND u.model=p.scope_filter) OR (p.scope='project' AND u.project_id=p.scope_filter))),0)::numeric AS spend
 FROM budget_policies p WHERE p.tenant_id=$1 AND p.is_active
), breaches AS MATERIALIZED (
 SELECT id,name,ROUND(spend/10000,2) AS cents,
 CASE WHEN hard_limit_cents IS NOT NULL AND spend>=hard_limit_cents::numeric*10000 THEN 'hard' ELSE 'soft' END AS level,
 CASE WHEN hard_limit_cents IS NOT NULL AND spend>=hard_limit_cents::numeric*10000 THEN hard_limit_cents ELSE soft_limit_cents END AS limit_cents,
 CASE WHEN hard_limit_cents IS NOT NULL AND spend>=hard_limit_cents::numeric*10000 THEN action_on_hard ELSE action_on_soft END AS action
 FROM spending WHERE (hard_limit_cents IS NOT NULL AND spend>=hard_limit_cents::numeric*10000) OR (soft_limit_cents IS NOT NULL AND spend>=soft_limit_cents::numeric*10000)
), named AS (
 SELECT *, 'Budget policy "'||name||'" '||level||' limit breached' AS title FROM breaches
), alerts AS (
 INSERT INTO cost_alerts(tenant_id,alert_type,severity,title,message,threshold_value,actual_value,metadata)
 SELECT $1,'budget_threshold',CASE WHEN level='hard' THEN 'critical' ELSE 'warning' END,title,
 'Current spend: $'||ROUND(cents/100,2)||', limit: $'||ROUND(limit_cents::numeric/100,2)||'.',limit_cents::numeric/100,cents/100,'{}'::jsonb
 FROM named n WHERE NOT EXISTS(SELECT 1 FROM cost_alerts a WHERE a.tenant_id=$1 AND a.alert_type='budget_threshold' AND a.title=n.title AND a.created_at>NOW()-INTERVAL '1 hour')
 RETURNING id
), evaluated AS (
 UPDATE budget_policies SET last_evaluated_at=NOW() WHERE tenant_id=$1 AND is_active RETURNING id
)
SELECT jsonb_build_object('breached_count',COUNT(*),'breaches',COALESCE(jsonb_agg(jsonb_build_object('policy_id',id,'policy_name',name,'level',level,'current_spend_dollars',cents/100,'limit_dollars',limit_cents::numeric/100,'action',action) ORDER BY id),'[]'::jsonb)) FROM breaches
