WITH admissions AS (
  SELECT i.task_id,i.run_id,i.admission_metadata AS metadata
  FROM github_mention_inbox i
  WHERE i.tenant_id=$1 AND i.installation_id=$2::bigint AND i.repository=$3 AND i.workspace_id=$4
    AND i.consumed_at IS NOT NULL
  UNION ALL
  SELECT j.task_id,j.run_id,i.admission_metadata->'post_clone_task'->'metadata'
  FROM github_mention_inbox i
  JOIN post_clone_admissions j ON j.parent_task_id=i.task_id AND j.tenant_id=i.tenant_id AND j.workspace_id=i.workspace_id
  WHERE i.tenant_id=$1 AND i.installation_id=$2::bigint AND i.repository=$3 AND i.workspace_id=$4
    AND i.consumed_at IS NOT NULL
  UNION ALL
  SELECT j.task_id,j.run_id,j.metadata FROM github_review_admissions j
  WHERE j.tenant_id=$1 AND j.installation_id=$2::bigint AND j.repository=$3 AND j.workspace_id=$4
  UNION ALL
  SELECT j.task_id,j.run_id,j.metadata FROM github_fix_admissions j
  WHERE j.tenant_id=$1 AND j.installation_id=$2::bigint AND j.repository=$3 AND j.workspace_id=$4
)
SELECT jsonb_build_object('task',t.id,'operation',op.operation)
FROM admissions a
JOIN tasks t ON t.id=a.task_id AND t.tenant_id=$1 AND t.workspace_id=$4
JOIN task_runs r ON r.id=a.run_id AND r.task_id=t.id AND r.tenant_id=$1
CROSS JOIN LATERAL (SELECT CASE
  WHEN t.status='pending' AND r.status='queued' THEN 'queued'
  WHEN t.status='running' AND r.status='running' THEN 'in_progress'
  WHEN t.status IN ('completed','failed','cancelled') AND r.status=t.status THEN 'completed'
  ELSE NULL END AS phase) lifecycle
CROSS JOIN LATERAL (SELECT 'status:'||t.id||':'||r.id||':'||lifecycle.phase AS operation) op
LEFT JOIN github_status_scan scan ON scan.tenant_id=$1 AND scan.installation_id=$2::bigint
  AND scan.repository=$3 AND scan.operation=op.operation
WHERE lifecycle.phase IS NOT NULL AND a.metadata->>'target_agent_name'=$5 AND a.metadata->>'model_ref'=$6
  AND NOT EXISTS (SELECT 1 FROM github_status_publications p WHERE p.tenant_id=$1
    AND p.installation_id=$2::bigint AND p.repository=$3 AND p.operation=op.operation)
  AND (NOT $8::boolean OR EXISTS (SELECT 1 FROM github_check_publications denied
    WHERE denied.tenant_id=$1 AND denied.installation_id=$2::bigint AND denied.repository=$3
      AND denied.workspace_id=$4 AND denied.worker=$5 AND denied.model=$6
      AND denied.external_id=t.id AND denied.existing_id IS NULL AND denied.permission_denied
      AND denied.commit_sha=COALESCE(a.metadata->>'github_check_head_sha',a.metadata->>'pr_head_sha',a.metadata->>'head_sha')))
ORDER BY scan.checked_at NULLS FIRST,t.created_at,t.id
LIMIT $7::integer FOR UPDATE OF t SKIP LOCKED
