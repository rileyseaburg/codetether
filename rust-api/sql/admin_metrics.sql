WITH user_stats AS (
 SELECT count(*) AS total_users,
 count(*) FILTER(WHERE status='active') AS active_users,
 count(*) FILTER(WHERE created_at>$1::timestamptz-INTERVAL '24 hours') AS users_last_24h,
 count(*) FILTER(WHERE created_at>$1::timestamptz-INTERVAL '7 days') AS users_last_7d,
 count(*) FILTER(WHERE created_at>$1::timestamptz-INTERVAL '30 days') AS users_last_30d,
 count(*) FILTER(WHERE status='pending_verification') AS pending_verification,
 count(*) FILTER(WHERE status='suspended') AS suspended FROM users
), tenant_stats AS (
 SELECT count(*) AS total_tenants,
 count(*) FILTER(WHERE k8s_namespace IS NOT NULL) AS tenants_with_k8s,
 count(*) FILTER(WHERE created_at>$1::timestamptz-INTERVAL '24 hours') AS tenants_last_24h,
 count(*) FILTER(WHERE created_at>$1::timestamptz-INTERVAL '7 days') AS tenants_last_7d
 FROM tenants
), plans AS (
 SELECT COALESCE(plan,'free') AS plan,count(*) AS n FROM tenants GROUP BY COALESCE(plan,'free')
), tiers AS (
 SELECT tier_id AS tier,count(*) AS n,
 count(*) FILTER(WHERE tier_id<>'free') AS active
 FROM users WHERE tier_id IS NOT NULL GROUP BY tier_id
 UNION ALL
 SELECT COALESCE(plan,'free'),count(*),
 count(*) FILTER(WHERE COALESCE(plan,'free')<>'free' AND COALESCE(stripe_subscription_id,'')<>'')
 FROM tenants GROUP BY COALESCE(plan,'free')
), tier_totals AS (
 SELECT tier,sum(n) AS n,sum(active) AS active FROM tiers GROUP BY tier
), billing_alerts AS (
 SELECT count(*) FILTER(WHERE stripe_subscription_status='past_due') AS past_due,
 count(*) FILTER(WHERE stripe_subscription_status='canceled' AND updated_at>$1::timestamptz-INTERVAL '30 days') AS canceled,
 count(*) FILTER(WHERE tenant_id IS NULL AND status='active') AS orphans FROM users
), task_alerts AS (
 SELECT count(*) AS failures FROM tasks
 WHERE status='failed' AND updated_at>$1::timestamptz-INTERVAL '1 hour'
), alerts AS (
 SELECT 1 AS position,'warning' AS level,past_due||' users have past due subscriptions' AS message,
 $1::timestamptz AS timestamp,'billing' AS source FROM billing_alerts WHERE past_due>0
 UNION ALL
 SELECT 2,'warning',failures||' tasks failed in the last hour',$1::timestamptz,'tasks'
 FROM task_alerts WHERE failures>10
 UNION ALL
 SELECT 3,'info',orphans||' active users without tenant assignment',$1::timestamptz,'provisioning'
 FROM billing_alerts WHERE orphans>0
), recent AS (
 SELECT u.id,u.email,COALESCE(NULLIF(trim(COALESCE(u.first_name,'')||' '||COALESCE(u.last_name,'')),''),'Unknown') AS name,
 u.status,COALESCE(u.tier_id,'free') AS tier,t.display_name AS tenant,
 COALESCE(t.k8s_namespace,'')<>'' AS has_k8s,u.created_at
 FROM users u LEFT JOIN tenants t ON t.id=u.tenant_id
 ORDER BY u.created_at DESC NULLS LAST,u.id LIMIT 10
), tasks_recent AS (
 SELECT COALESCE(status,'unknown') AS status,count(*) AS n FROM tasks
 WHERE created_at>$1::timestamptz-INTERVAL '24 hours' GROUP BY COALESCE(status,'unknown')
)
SELECT jsonb_build_object(
 'generated_at',$1::timestamptz,
 'users',(SELECT to_jsonb(user_stats) FROM user_stats),
 'tenants',(SELECT to_jsonb(tenant_stats)||jsonb_build_object('tenants_by_plan',
   COALESCE((SELECT jsonb_object_agg(plan,n) FROM plans),'{}'::jsonb)) FROM tenant_stats),
 'subscriptions',jsonb_build_object(
   'total_subscriptions',COALESCE((SELECT sum(n) FROM tier_totals),0),
   'active_subscriptions',COALESCE((SELECT sum(active) FROM tier_totals),0),
   'mrr_estimate',COALESCE((SELECT sum(active*CASE tier WHEN 'pro' THEN 297 WHEN 'agency' THEN 497 WHEN 'enterprise' THEN 997 ELSE 0 END) FROM tier_totals),0),
   'subscriptions_by_tier',COALESCE((SELECT jsonb_object_agg(tier,n) FROM tier_totals),'{}'::jsonb),
   'past_due',(SELECT past_due FROM billing_alerts),'canceled_last_30d',(SELECT canceled FROM billing_alerts)),
 'alerts',COALESCE((SELECT jsonb_agg(to_jsonb(alerts)-'position' ORDER BY position) FROM alerts),'[]'::jsonb),
 'recent_signups',COALESCE((SELECT jsonb_agg(to_jsonb(recent) ORDER BY created_at DESC NULLS LAST,id) FROM recent),'[]'::jsonb),
 'recent_tasks',COALESCE((SELECT jsonb_object_agg(status,n) FROM tasks_recent),'{}'::jsonb)
)
