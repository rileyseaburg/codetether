WITH candidates AS (
    SELECT t.id,t.completed_at,jsonb_build_object(
        'id',t.id,'run_id',r.id,'result',t.result,'worker',i.worker,'model',i.model,
        'context',i.context,'plan',i.admission_metadata) AS payload
    FROM github_mention_inbox i
    JOIN post_clone_admissions j ON j.tenant_id=i.tenant_id AND j.parent_task_id=i.task_id
                               AND j.workspace_id=i.workspace_id
    JOIN tasks parent ON parent.id=i.task_id AND parent.tenant_id=i.tenant_id
                     AND parent.workspace_id=i.workspace_id AND parent.status='completed'
    JOIN tasks t ON t.id=j.task_id AND t.tenant_id=i.tenant_id AND t.workspace_id=i.workspace_id
    JOIN task_runs r ON r.id=j.run_id AND r.task_id=t.id AND r.tenant_id=t.tenant_id
    WHERE i.tenant_id=$1 AND i.installation_id=$2::bigint AND i.repository=$3
      AND i.workspace_id=$4 AND i.admission_metadata IS NOT NULL AND i.consumed_at IS NOT NULL
      AND t.status='completed' AND r.status='completed'
    UNION ALL
    SELECT t.id,t.completed_at,jsonb_build_object(
        'id',t.id,'run_id',r.id,'result',t.result,'worker',f.metadata->>'target_agent_name',
        'model',f.metadata->>'model_ref','kind','fix','plan',f.metadata,
        'pr_number',f.pr_number,'original_head',f.head_sha) AS payload
    FROM github_fix_admissions f
    JOIN tasks t ON t.id=f.task_id AND t.tenant_id=f.tenant_id AND t.workspace_id=f.workspace_id
    JOIN task_runs r ON r.id=f.run_id AND r.task_id=t.id AND r.tenant_id=f.tenant_id
    WHERE f.tenant_id=$1 AND f.installation_id=$2::bigint AND f.repository=$3
      AND f.workspace_id=$4 AND t.status='completed' AND r.status='completed'
)
SELECT payload FROM candidates c
WHERE ($5::text IS NULL OR c.id=$5)
  AND ($6::boolean OR NOT EXISTS (
      SELECT 1 FROM github_comment_publications p
      WHERE p.tenant_id=$1 AND p.installation_id=$2::bigint
        AND p.repository=$3 AND p.operation='terminal:'||c.id AND p.state='sent'
  ))
ORDER BY c.completed_at NULLS LAST,c.id
LIMIT 1
