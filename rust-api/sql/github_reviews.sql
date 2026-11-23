SELECT jsonb_build_object('task',t.id,'run',r.id,'result',t.result,'error',t.error,'metadata',j.metadata)
FROM github_review_admissions j
JOIN tasks t ON t.id=j.task_id AND t.tenant_id=j.tenant_id AND t.workspace_id=j.workspace_id
JOIN task_runs r ON r.id=j.run_id AND r.task_id=t.id AND r.tenant_id=j.tenant_id
WHERE j.tenant_id=$1 AND j.installation_id=$2::bigint AND j.repository=$3 AND j.workspace_id=$4
  AND t.status='completed' AND r.status='completed'
  AND NOT EXISTS (SELECT 1 FROM github_review_publications p
    WHERE p.tenant_id=j.tenant_id AND p.installation_id=j.installation_id
      AND p.repository=j.repository AND p.operation='review:'||t.id AND p.state='sent')
ORDER BY t.completed_at NULLS LAST,t.id
LIMIT 1
