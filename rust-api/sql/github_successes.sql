SELECT jsonb_build_object('id',t.id,'run_id',r.id,'result',t.result,'worker',i.worker,'model',i.model,
                         'context',i.context,'plan',i.admission_metadata)
FROM github_mention_inbox i
JOIN post_clone_admissions j ON j.tenant_id=i.tenant_id AND j.parent_task_id=i.task_id
                           AND j.workspace_id=i.workspace_id
JOIN tasks parent ON parent.id=i.task_id AND parent.tenant_id=i.tenant_id
                 AND parent.workspace_id=i.workspace_id AND parent.status='completed'
JOIN tasks t ON t.id=j.task_id AND t.tenant_id=i.tenant_id AND t.workspace_id=i.workspace_id
JOIN task_runs r ON r.id=j.run_id AND r.task_id=t.id AND r.tenant_id=t.tenant_id
WHERE i.tenant_id=$1 AND i.installation_id=$2::bigint AND i.repository=$3
  AND i.workspace_id=$4 AND i.admission_metadata IS NOT NULL AND i.consumed_at IS NOT NULL
  AND ($5::text IS NULL OR t.id=$5)
  AND t.status='completed' AND r.status='completed'
  AND ($6::boolean OR NOT EXISTS (
      SELECT 1 FROM github_comment_publications p
      WHERE p.tenant_id=i.tenant_id AND p.installation_id=i.installation_id
        AND p.repository=i.repository AND p.operation='terminal:'||t.id AND p.state='sent'
  ))
ORDER BY t.completed_at NULLS LAST,t.id
LIMIT 1
