SELECT jsonb_build_object(
 'workspace_id',w.id,'name',w.name,
 'watch_mode',COALESCE(c.enabled,false),'configured',c.workspace_id IS NOT NULL,
 'interval',COALESCE(c.interval_seconds,5),
 'pending_tasks',(SELECT count(*) FROM tasks t WHERE t.workspace_id=w.id AND t.tenant_id=$2 AND t.status IN ('pending','queued')),
 'running_tasks',(SELECT count(*) FROM tasks t WHERE t.workspace_id=w.id AND t.tenant_id=$2 AND t.status IN ('assigned','running')),
 'status',CASE WHEN EXISTS(SELECT 1 FROM tasks t WHERE t.workspace_id=w.id AND t.tenant_id=$2 AND t.status IN ('assigned','running')) THEN 'busy'
               WHEN c.enabled THEN 'watching' ELSE 'idle' END,
 'worker_registered',EXISTS(SELECT 1 FROM workers r WHERE r.worker_id=w.worker_id AND r.tenant_id=$2 AND r.status='active'))
FROM workspaces w LEFT JOIN workspace_watch_controls c ON c.workspace_id=w.id AND c.tenant_id=w.tenant_id
WHERE w.id=$1 AND w.tenant_id=$2
