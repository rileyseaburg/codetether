-- Resolve a legacy session-only reply address inside the authenticated tenant.
-- Reauthorization and the insertion statement recheck ownership after this read.
SELECT w.id
FROM sessions s JOIN workspaces w ON w.id = s.workspace_id
WHERE s.id = $1 AND w.tenant_id = $2
  AND (s.tenant_id IS NULL OR s.tenant_id = $2)
LIMIT 2
