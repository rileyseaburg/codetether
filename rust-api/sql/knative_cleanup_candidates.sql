WITH latest AS (
 SELECT DISTINCT ON (o.workspace_id,o.session_id)
 o.workspace_id,o.session_id,o.task_id,o.plan->>'namespace' AS namespace,
 o.plan->>'kube_address' AS kube_address,
 o.receipts->'provisioned'->>'service_uid' AS service_uid,
 o.receipts->'provisioned'->>'trigger_uid' AS trigger_uid
 FROM agent_trigger_operations o
 WHERE o.tenant_id=$1 AND o.status='completed' AND o.phase='published'

 AND COALESCE(o.receipts->'provisioned'->>'service_uid','')<>''
 AND COALESCE(o.receipts->'provisioned'->>'trigger_uid','')<>''
 ORDER BY o.workspace_id,o.session_id,o.created_at DESC,o.task_id DESC
)
SELECT jsonb_build_object('workspace_id',p.workspace_id,'session_id',p.session_id,
 'namespace',p.namespace,'service_uid',p.service_uid,'trigger_uid',p.trigger_uid,
 'operation_key',COALESCE(g.operation_key,'gc-'||p.task_id),'existing',g.operation_key IS NOT NULL)
FROM latest p
JOIN workspaces w ON w.id=p.workspace_id AND w.tenant_id=$1
JOIN sessions s ON s.id=p.session_id AND s.workspace_id=w.id AND (s.tenant_id=$1 OR s.tenant_id IS NULL)
LEFT JOIN knative_cleanup_operations g ON g.tenant_id=$1 AND g.workspace_id=w.id
 AND g.session_id=s.id AND g.phase<>'completed'
WHERE p.namespace=$2 AND p.kube_address=$3
 AND COALESCE(s.last_activity_at,s.updated_at,s.created_at)<$4::timestamptz
 AND NOT EXISTS(SELECT 1 FROM tasks t WHERE t.workspace_id=w.id AND t.tenant_id=$1 AND t.status IN ('pending','queued','assigned','running'))
 AND NOT EXISTS(SELECT 1 FROM interactive_session_operations i WHERE i.workspace_id=w.id AND i.tenant_id=$1 AND i.status<>'completed')
 AND NOT EXISTS(SELECT 1 FROM agent_trigger_operations a WHERE a.workspace_id=w.id AND a.tenant_id=$1 AND a.status<>'completed')
 AND (g.operation_key IS NULL OR (g.namespace=p.namespace AND g.service_uid=p.service_uid AND g.trigger_uid=p.trigger_uid))
 AND NOT EXISTS(SELECT 1 FROM knative_cleanup_operations done WHERE done.tenant_id=$1 AND done.workspace_id=w.id AND done.session_id=s.id AND done.namespace=p.namespace AND done.service_uid=p.service_uid AND done.trigger_uid=p.trigger_uid AND done.phase='completed')
ORDER BY (g.operation_key IS NULL),g.updated_at NULLS LAST,s.created_at,w.id,s.id
LIMIT $5::integer
