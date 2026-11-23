-- Match the legacy dashboard's stored-resource counts (not invoice usage).
SELECT jsonb_build_object(
    'tasks_used', LEAST((SELECT count(*) FROM tasks WHERE tenant_id=t.id),10000),
    'tasks_limit', CASE t.plan WHEN 'pro' THEN 5000 WHEN 'enterprise' THEN -1 ELSE 100 END,
    'workers_used', (SELECT count(*) FROM workers WHERE tenant_id=t.id),
    'workers_limit', CASE t.plan WHEN 'pro' THEN 5 WHEN 'enterprise' THEN -1 ELSE 1 END,
    'codebases_used', (SELECT count(*) FROM workspaces WHERE tenant_id=t.id),
    'codebases_limit', CASE t.plan WHEN 'pro' THEN 20 WHEN 'enterprise' THEN -1 ELSE 3 END
) FROM tenants t WHERE t.id=$1
