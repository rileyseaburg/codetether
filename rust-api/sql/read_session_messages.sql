-- $1 session, $2 workspace, $3 tenant, $4 limit.
-- A separate authorization result distinguishes access loss from empty history.
WITH authorized AS (
    SELECT s.id
    FROM sessions s
    JOIN workspaces w ON w.id = s.workspace_id
    WHERE s.id = $1 AND w.id = $2 AND w.tenant_id = $3
      AND (s.tenant_id IS NULL OR s.tenant_id = $3)
    FOR SHARE OF s, w
), messages AS (
    SELECT m.* FROM session_messages m
    JOIN authorized a ON a.id = m.session_id
    ORDER BY m.created_at ASC, m.id ASC
    LIMIT $4
)
SELECT jsonb_build_object(
    'authorized', EXISTS (SELECT 1 FROM authorized),
    'messages', COALESCE(
        (SELECT jsonb_agg(to_jsonb(m) ORDER BY m.created_at ASC, m.id ASC) FROM messages m),
        '[]'::jsonb
    )
)
