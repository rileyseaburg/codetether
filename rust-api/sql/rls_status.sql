WITH expected(name) AS (
    VALUES ('workers'), ('workspaces'), ('tasks'), ('sessions'), ('rbac_user_roles')
)
SELECT jsonb_build_object(
    'database_available', true,
    'enabled', bool_and(COALESCE(c.relrowsecurity, false)),
    'tables', jsonb_object_agg(e.name, jsonb_build_object(
        'exists', c.oid IS NOT NULL,
        'rls_enabled', COALESCE(c.relrowsecurity, false),
        'rls_forced', COALESCE(c.relforcerowsecurity, false),
        'policy_count', (SELECT count(*) FROM pg_policy p WHERE p.polrelid=c.oid)
    ))
)
FROM expected e
LEFT JOIN pg_class c ON c.oid=to_regclass('public.' || e.name)
    AND c.relkind IN ('r', 'p')
