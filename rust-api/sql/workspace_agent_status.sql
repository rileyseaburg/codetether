-- Only the workspace's tenant-owned current session can contribute messages.
WITH workspace AS (
 SELECT w.* FROM workspaces w WHERE w.id=$1 AND w.tenant_id=$2
 AND (w.worker_id IS NULL OR EXISTS (
   SELECT 1 FROM workers worker WHERE worker.worker_id=w.worker_id AND worker.tenant_id=$2))
), current_session AS (
 SELECT s.id FROM sessions s JOIN workspace w ON w.session_id=s.id AND s.workspace_id=w.id
 WHERE s.tenant_id=$2
), recent AS (
 SELECT m.id,m.role,m.content,m.model,m.cost,m.tokens,m.tool_calls,m.created_at
 FROM session_messages m JOIN current_session s ON s.id=m.session_id
 ORDER BY m.created_at DESC,m.id DESC LIMIT 10
), result AS (
 SELECT w.id,w.name,w.path,w.description,w.created_at AS registered_at,
 COALESCE(w.agent_config,'{}'::jsonb) AS agent_config,
 (SELECT max(t.created_at) FROM tasks t WHERE t.workspace_id=w.id AND t.tenant_id=$2) AS last_triggered,
 w.status,w.agent_port,(SELECT id FROM current_session) AS session_id,w.worker_id,
 COALESCE((SELECT to_jsonb(c.enabled) FROM workspace_watch_controls c WHERE c.workspace_id=w.id AND c.tenant_id=$2),'false'::jsonb) AS watch_mode,
 COALESCE((SELECT to_jsonb(c.interval_seconds) FROM workspace_watch_controls c WHERE c.workspace_id=w.id AND c.tenant_id=$2),'5'::jsonb) AS watch_interval,
 COALESCE((SELECT jsonb_agg(to_jsonb(r) ORDER BY r.created_at,r.id) FROM recent r),'[]'::jsonb) AS recent_messages
 FROM workspace w
)
SELECT CASE WHEN octet_length(to_jsonb(result)::text)>1000000
 THEN jsonb_build_object('__oversized',true) ELSE to_jsonb(result) END FROM result
