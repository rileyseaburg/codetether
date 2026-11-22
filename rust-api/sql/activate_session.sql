-- $1 verified session, $2 verified workspace, $3 verified tenant.
WITH authorized AS (
    SELECT id FROM sessions
    WHERE id = $1 AND workspace_id = $2
      AND (tenant_id IS NULL OR tenant_id = $3)
    FOR SHARE
)
UPDATE workspaces w SET session_id = $1, updated_at = NOW()
WHERE w.id = $2 AND w.tenant_id = $3
  AND EXISTS (SELECT 1 FROM authorized)
RETURNING w.id
