-- $1 verified workspace, $2 verified tenant, $3 verified session ID.
WITH authorized AS (
    SELECT id FROM workspaces WHERE id = $1 AND tenant_id = $2 FOR SHARE
), selected AS (
    SELECT s.* FROM sessions s JOIN authorized a ON a.id = s.workspace_id
    WHERE s.id = $3 AND (s.tenant_id IS NULL OR s.tenant_id = $2)
)
SELECT json_build_object(
    'authorized', EXISTS (SELECT 1 FROM authorized),
    'sessions', COALESCE((SELECT json_agg(selected) FROM selected), '[]'::json)
)
