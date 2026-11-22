-- $1..$9: id, session_id, role, content, model, cost, tokens, tool_calls, created_at.
-- $10..$12: verified workspace_id, tenant_id, and assigned worker_id.
WITH authorized AS (
    SELECT s.id
    FROM sessions s
    JOIN workspaces w ON w.id = s.workspace_id
    JOIN workers worker ON worker.worker_id = w.worker_id
    WHERE s.id = $2 AND w.id = $10 AND w.tenant_id = $11
      AND (s.tenant_id IS NULL OR s.tenant_id = $11)
      AND w.worker_id = $12 AND worker.tenant_id = $11
    FOR SHARE OF s, w, worker
)
INSERT INTO session_messages
    (id, session_id, role, content, model, cost, tokens, tool_calls, created_at)
SELECT $1, authorized.id, $3, $4, $5, $6::double precision,
       $7::jsonb, $8::jsonb, $9::timestamptz
FROM authorized
ON CONFLICT (id) DO UPDATE SET
    content = EXCLUDED.content,
    tokens = EXCLUDED.tokens,
    tool_calls = EXCLUDED.tool_calls
WHERE session_messages.session_id = EXCLUDED.session_id
RETURNING session_messages.id
