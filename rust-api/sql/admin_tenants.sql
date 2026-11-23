WITH page AS (
 SELECT t.id,t.realm_name,t.display_name,t.plan,t.stripe_customer_id,t.stripe_subscription_id,
        t.created_at,t.updated_at,t.k8s_namespace,t.k8s_external_url,
        (SELECT count(*) FROM users u WHERE u.tenant_id=t.id) AS user_count
 FROM tenants t
 WHERE ($1::text IS NULL OR t.plan=$1)
   AND ($2::boolean IS NULL OR (t.k8s_namespace IS NOT NULL)=$2)
 ORDER BY t.created_at DESC NULLS LAST,t.id LIMIT $3::int OFFSET $4::int
)
SELECT jsonb_build_object('tenants',COALESCE((SELECT jsonb_agg(to_jsonb(page) ORDER BY created_at DESC NULLS LAST,id) FROM page),'[]'::jsonb),
 'limit',$3::int,'offset',$4::int)
