SELECT jsonb_build_object(
    'id',t.id,'status',t.status,'error',t.error,'result',t.result,
    'context',i.context,'worker',i.worker,'model',i.model
)
FROM github_mention_inbox i
JOIN LATERAL (
    SELECT i.task_id AS task_id,i.run_id AS run_id
    UNION ALL
    SELECT j.task_id,j.run_id FROM post_clone_admissions j
    WHERE j.tenant_id=i.tenant_id AND j.parent_task_id=i.task_id
      AND j.workspace_id=i.workspace_id
) link ON TRUE
JOIN tasks t ON t.id=link.task_id AND t.tenant_id=i.tenant_id AND t.workspace_id=i.workspace_id
JOIN task_runs r ON r.id=link.run_id AND r.task_id=t.id AND r.tenant_id=t.tenant_id
WHERE i.tenant_id=$1 AND i.installation_id=$2::bigint AND i.repository=$3
  AND i.workspace_id=$4 AND i.admission_metadata IS NOT NULL AND i.consumed_at IS NOT NULL
  AND t.status IN ('failed','cancelled') AND r.status=t.status
  AND NOT EXISTS (
      SELECT 1 FROM github_comment_publications p
      WHERE p.tenant_id=i.tenant_id AND p.installation_id=i.installation_id
        AND p.repository=i.repository AND p.operation='terminal:'||t.id AND p.state='sent'
  )
ORDER BY t.completed_at NULLS LAST,t.id
LIMIT 1
