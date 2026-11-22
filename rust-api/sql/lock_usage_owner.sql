-- Run inside a READ COMMITTED transaction. Retain locks until commit/rollback.
-- $1 tenant, $2 session, $3 message. Exactly one row is required.
SELECT t.id
FROM tenants t
JOIN workspaces w ON w.tenant_id = t.id
JOIN sessions s ON s.workspace_id = w.id
JOIN session_messages m ON m.session_id = s.id
WHERE t.id = $1 AND s.id = $2 AND m.id = $3
  AND (s.tenant_id IS NULL OR s.tenant_id = t.id)
FOR UPDATE OF t
FOR SHARE OF w, s, m
