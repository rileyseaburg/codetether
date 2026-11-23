WITH tenant AS (SELECT * FROM tenants WHERE id=$1), monthly AS (
 SELECT COALESCE(SUM(cost_micro_cents),0)::numeric AS spend FROM token_usage
 WHERE tenant_id=$1 AND created_at>=date_trunc('month',$2::timestamptz AT TIME ZONE 'UTC') AT TIME ZONE 'UTC' AND created_at<=$2::timestamptz
), blocked AS (
 SELECT p.id,p.name FROM budget_policies p
 CROSS JOIN LATERAL (SELECT COALESCE(SUM(cost_micro_cents),0)::numeric AS spend FROM token_usage u WHERE u.tenant_id=$1 AND u.created_at>=date_trunc(CASE p.period WHEN 'daily' THEN 'day' WHEN 'weekly' THEN 'week' WHEN 'monthly' THEN 'month' END,$2::timestamptz AT TIME ZONE 'UTC') AT TIME ZONE 'UTC' AND u.created_at<=$2::timestamptz AND (p.scope_filter IS NULL OR (p.scope='user' AND u.user_id=p.scope_filter) OR (p.scope='model' AND u.model=p.scope_filter) OR (p.scope='project' AND u.project_id=p.scope_filter))) usage
 WHERE p.tenant_id=$1 AND p.is_active AND p.hard_limit_cents IS NOT NULL AND p.action_on_hard IN ('block','alert+block') AND spend>=p.hard_limit_cents::numeric*10000
 ORDER BY p.id LIMIT 1
), decision AS (
 SELECT CASE WHEN billing_model='prepaid' AND COALESCE(token_balance_micro_cents,0)<=0 THEN 'Prepaid balance exhausted. Add credits to continue.'
 WHEN monthly_spend_limit_cents IS NOT NULL AND spend>=monthly_spend_limit_cents::numeric*10000 THEN 'Monthly spending limit of $'||ROUND(monthly_spend_limit_cents::numeric/100)||' reached.'
 WHEN EXISTS(SELECT 1 FROM blocked) THEN 'Budget policy "'||(SELECT name FROM blocked)||'" hard limit reached.' END AS reason FROM tenant,monthly
), alert AS (
 INSERT INTO cost_alerts(tenant_id,alert_type,severity,title,message,threshold_value,actual_value,metadata)
 SELECT $1,'budget_threshold','warning','Spending alert threshold reached',
 'Monthly spend has reached $'||ROUND(spend/1000000,2)||', alert threshold is $'||ROUND(monthly_spend_alert_cents::numeric/100,2)||'.',monthly_spend_alert_cents::numeric/100,spend/1000000,'{}'::jsonb
 FROM tenant,monthly WHERE (billing_model IS DISTINCT FROM 'prepaid' OR token_balance_micro_cents>0)
 AND monthly_spend_limit_cents IS NOT NULL AND spend<monthly_spend_limit_cents::numeric*10000
 AND monthly_spend_alert_cents>0 AND spend>=monthly_spend_alert_cents::numeric*10000 AND spend-500000<monthly_spend_alert_cents::numeric*10000
 AND NOT EXISTS(SELECT 1 FROM cost_alerts WHERE tenant_id=$1 AND alert_type='budget_threshold' AND title='Spending alert threshold reached' AND created_at>NOW()-INTERVAL '1 hour') RETURNING id
)
SELECT jsonb_build_object('allowed',reason IS NULL,'reason',reason) FROM decision
