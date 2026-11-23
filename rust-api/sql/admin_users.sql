WITH filtered AS MATERIALIZED (
 SELECT u.id,u.email,u.first_name,u.last_name,u.status,u.email_verified,u.tenant_id,
        u.tier_id,u.tasks_used_this_month,u.tasks_limit,u.created_at,u.updated_at,
        u.last_login_at,u.stripe_customer_id,t.display_name AS tenant_name,
        t.k8s_namespace,t.k8s_external_url
 FROM users u LEFT JOIN tenants t ON t.id=u.tenant_id
 WHERE ($1::text IS NULL OR u.status=$1) AND ($2::text IS NULL OR u.tier_id=$2)
), page AS (
 SELECT * FROM filtered ORDER BY created_at DESC NULLS LAST,id LIMIT $3::int OFFSET $4::int
)
SELECT jsonb_build_object('users',COALESCE((SELECT jsonb_agg(to_jsonb(page) ORDER BY created_at DESC NULLS LAST,id) FROM page),'[]'::jsonb),
 'total',(SELECT count(*) FROM filtered),'limit',$3::int,'offset',$4::int)
