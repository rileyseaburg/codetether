-- Parameters mirror the canonical session record; $2/$10 are verified scope.
WITH authorized AS (
    SELECT id FROM workspaces WHERE id = $2 AND tenant_id = $10 FOR SHARE
)
INSERT INTO sessions
    (id, workspace_id, project_id, directory, title, version, summary, created_at, updated_at, tenant_id)
SELECT $1, authorized.id, $3, $4, $5, $6, $7::jsonb, $8::timestamptz, $9::timestamptz, $10
FROM authorized
ON CONFLICT (id) DO UPDATE SET
    title = EXCLUDED.title,
    version = EXCLUDED.version,
    summary = EXCLUDED.summary,
    updated_at = NOW(),
    tenant_id = EXCLUDED.tenant_id
WHERE sessions.workspace_id = EXCLUDED.workspace_id
  AND (sessions.tenant_id IS NULL OR sessions.tenant_id = EXCLUDED.tenant_id)
RETURNING sessions.id
