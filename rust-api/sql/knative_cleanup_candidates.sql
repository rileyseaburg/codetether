WITH latest AS (
 SELECT DISTINCT ON (o.workspace_id,o.session_id)
 o.workspace_id,o.session_id,o.task_id,o.plan->>'namespace' AS namespace,
 o.plan->>'kube_address' AS kube_address,
 o.receipts->'provisioned'->>'service_uid' AS service_uid,
 o.receipts->'provisioned'->>'trigger_uid' AS trigger_uid,o.created_at
 FROM agent_trigger_operations o
 WHERE o.tenant_id=$1 AND o.status='completed' AND o.phase='published'
 AND COALESCE(o.receipts->'provisioned'->>'service_uid','')<>''
 AND COALESCE(o.receipts->'provisioned'->>'trigger_uid','')<>''
 ORDER BY o.workspace_id,o.session_id,o.created_at DESC,o.task_id DESC
), candidates AS (
 SELECT g.workspace_id,g.session_id,g.namespace,g.service_uid,g.trigger_uid,
 g.operation_key,true AS existing,g.updated_at AS priority,(g.orphan OR NOT EXISTS(SELECT 1 FROM sessions s WHERE s.id=g.session_id)) AS orphan
 FROM knative_cleanup_operations g
 WHERE g.tenant_id=$1 AND g.namespace=$2 AND g.kube_address=$3 AND g.phase<>'completed'
 UNION ALL
 SELECT p.workspace_id,p.session_id,p.namespace,p.service_uid,p.trigger_uid,
 'gc-'||p.task_id,false,p.created_at,NOT EXISTS(SELECT 1 FROM sessions s WHERE s.id=p.session_id)
 FROM latest p
 WHERE p.namespace=$2 AND p.kube_address=$3
 AND NOT EXISTS(SELECT 1 FROM knative_cleanup_operations g WHERE g.tenant_id=$1 AND g.workspace_id=p.workspace_id AND g.session_id=p.session_id AND
 (g.phase<>'completed' OR (g.namespace=p.namespace AND g.service_uid=p.service_uid AND g.trigger_uid=p.trigger_uid AND g.phase='completed')))
)
SELECT jsonb_build_object('workspace_id',p.workspace_id,'session_id',p.session_id,
 'namespace',p.namespace,'service_uid',p.service_uid,'trigger_uid',p.trigger_uid,
 'operation_key',p.operation_key,'existing',p.existing,'orphan',p.orphan)
FROM candidates p
LEFT JOIN workspaces w ON w.id=p.workspace_id
LEFT JOIN sessions s ON s.id=p.session_id
WHERE (
 (p.orphan AND s.id IS NULL AND (w.id IS NULL OR w.tenant_id=$1))
 OR
 (NOT p.orphan AND w.tenant_id=$1 AND s.workspace_id=w.id AND (s.tenant_id=$1 OR s.tenant_id IS NULL)
 AND ((s.worker_status='terminated' AND s.knative_service_name IS NOT NULL)
 OR COALESCE(s.last_activity_at,s.updated_at,s.created_at)<$4::timestamptz))
)
 AND NOT EXISTS(SELECT 1 FROM tasks t WHERE t.workspace_id=p.workspace_id AND (p.orphan OR t.tenant_id=$1) AND t.status IN ('pending','queued','assigned','running'))
 AND NOT EXISTS(SELECT 1 FROM interactive_session_operations i WHERE i.workspace_id=p.workspace_id AND (p.orphan OR i.tenant_id=$1) AND i.status<>'completed')
 AND NOT EXISTS(SELECT 1 FROM agent_trigger_operations a WHERE a.workspace_id=p.workspace_id AND (p.orphan OR a.tenant_id=$1) AND a.status<>'completed')
ORDER BY p.existing DESC,p.priority,p.workspace_id,p.session_id
LIMIT $5::integer
