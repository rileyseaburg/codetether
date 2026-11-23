SELECT jsonb_build_object('workspace_id',s.workspace_id,'session_id',s.id)
FROM sessions s JOIN workspaces w ON w.id=s.workspace_id
WHERE w.tenant_id=$1 AND (s.tenant_id=$1 OR s.tenant_id IS NULL)
 AND s.knative_service_name='codetether-session-'||s.id
 AND (s.worker_status='terminated' OR COALESCE(s.last_activity_at,s.updated_at,s.created_at)<$2::timestamptz)
 AND NOT EXISTS(SELECT 1 FROM knative_cleanup_operations g WHERE g.tenant_id=$1 AND g.workspace_id=w.id AND g.session_id=s.id AND g.phase<>'completed')
 AND NOT EXISTS(SELECT 1 FROM tasks t WHERE t.workspace_id=w.id AND t.tenant_id=$1 AND t.status IN ('pending','queued','assigned','running'))
 AND NOT EXISTS(SELECT 1 FROM interactive_session_operations i WHERE i.workspace_id=w.id AND i.tenant_id=$1 AND i.status<>'completed')
 AND NOT EXISTS(SELECT 1 FROM agent_trigger_operations a WHERE a.workspace_id=w.id AND a.tenant_id=$1 AND a.status<>'completed')
ORDER BY COALESCE(s.last_activity_at,s.updated_at,s.created_at),s.id
LIMIT $3::integer
