-- $1 verified workspace, $2 verified tenant, $3 limit.
WITH authorized AS (
    SELECT id FROM workspaces WHERE id = $1 AND tenant_id = $2 FOR SHARE
), listed AS (
    SELECT s.* FROM sessions s JOIN authorized a ON a.id = s.workspace_id
    WHERE s.tenant_id IS NULL OR s.tenant_id = $2
    ORDER BY s.updated_at DESC, s.id ASC
    LIMIT $3
)
SELECT json_build_object(
    'authorized', EXISTS (SELECT 1 FROM authorized),
    'sessions', COALESCE((SELECT json_agg(listed ORDER BY updated_at DESC, id ASC) FROM listed), '[]'::json)
)
