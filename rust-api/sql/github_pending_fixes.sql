SELECT jsonb_build_object('task',t.id,'run',r.id,'result',t.result,'error',t.error,
                          'metadata',j.metadata,'published_body',p.body)
FROM github_review_admissions j
JOIN tasks t ON t.id=j.task_id AND t.tenant_id=j.tenant_id AND t.workspace_id=j.workspace_id
JOIN task_runs r ON r.id=j.run_id AND r.task_id=t.id AND r.tenant_id=j.tenant_id
JOIN github_review_publications p ON p.tenant_id=j.tenant_id
  AND p.installation_id=j.installation_id AND p.repository=j.repository
  AND p.workspace_id=j.workspace_id AND p.operation='review:'||t.id
  AND p.commit_sha=j.metadata->>'pr_head_sha'
  AND p.pr_number::text=j.metadata->>'pr_number'
WHERE j.tenant_id=$1 AND j.installation_id=$2::bigint AND j.repository=$3 AND j.workspace_id=$4
  AND p.worker=$5 AND p.model=$6 AND p.state='sent' AND p.event IN ('REQUEST_CHANGES','COMMENT')
  AND t.status='completed' AND r.status='completed'
  AND NOT EXISTS (SELECT 1 FROM github_fix_admissions f WHERE f.tenant_id=j.tenant_id AND f.review_task_id=t.id)
ORDER BY COALESCE(j.last_fix_check_at,j.created_at),j.task_id
LIMIT $7::integer FOR UPDATE OF j SKIP LOCKED
