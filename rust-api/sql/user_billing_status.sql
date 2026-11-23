SELECT jsonb_build_object(
  'tier',COALESCE(NULLIF(u.tier_id,''),'free'),
  'tier_name',COALESCE(NULLIF(st.name,''),'Free'),
  'stripe_subscription_status',u.stripe_subscription_status,
  'current_period_end',u.stripe_current_period_end,
  'tasks_used',COALESCE(u.tasks_used_this_month,0),
  'tasks_limit',COALESCE(NULLIF(u.tasks_limit,0),10),
  'concurrency_limit',COALESCE(NULLIF(u.concurrency_limit,0),1),
  'max_runtime_seconds',COALESCE(NULLIF(u.max_runtime_seconds,0),600)
)
FROM users u LEFT JOIN subscription_tiers st ON st.id=u.tier_id
WHERE u.id=$1 AND u.tenant_id=$2 AND u.status='active'
