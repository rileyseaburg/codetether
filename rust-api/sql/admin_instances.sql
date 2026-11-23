SELECT jsonb_build_object('namespace',t.k8s_namespace,'tenant_id',t.id,
 'tenant_name',COALESCE(t.display_name,'Unknown'),
 'user_email',COALESCE((SELECT u.email FROM users u WHERE u.tenant_id=t.id ORDER BY u.created_at,u.id LIMIT 1),'Unknown'),
 'tier',COALESCE(t.plan,'free'),'external_url',t.k8s_external_url,'created_at',t.created_at)
FROM tenants t WHERE t.k8s_namespace IS NOT NULL ORDER BY t.id
