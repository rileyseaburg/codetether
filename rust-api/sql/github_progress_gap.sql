-- Operator diagnostic only: admission presence does not prove current permission
-- or publication readiness. Never infer trusted enrollment from task metadata.
SELECT jsonb_build_object(
  'run_id',r.id,
  'task_id',r.task_id,
  'workspace_id',t.workspace_id,
  'task_running',COALESCE(t.status='running',false),
  'workspace_owned',EXISTS(
    SELECT 1 FROM workspaces w WHERE w.id=t.workspace_id AND w.tenant_id=$1
  ),
  'installation_hint_present',COALESCE(
    jsonb_typeof(t.metadata->'github_installation_id') IN ('string','number'),false
  )
)
FROM task_runs r
LEFT JOIN tasks t ON t.id=r.task_id AND t.tenant_id=$1
WHERE r.tenant_id=$1 AND r.status='running'
  AND r.dispatch_mode='fire_and_forget' AND r.github_issue_url IS NOT NULL
  AND ($2::text IS NULL OR r.id COLLATE "C" > $2::text COLLATE "C")
  AND NOT EXISTS (
    SELECT 1 FROM github_mention_inbox i
    WHERE i.tenant_id=$1 AND i.task_id=r.task_id AND i.run_id=r.id
      AND i.workspace_id=t.workspace_id AND i.consumed_at IS NOT NULL
    UNION ALL
    SELECT 1 FROM post_clone_admissions j
    JOIN github_mention_inbox i ON i.task_id=j.parent_task_id
      AND i.tenant_id=j.tenant_id AND i.workspace_id=j.workspace_id
    WHERE j.tenant_id=$1 AND j.task_id=r.task_id AND j.run_id=r.id
      AND j.workspace_id=t.workspace_id AND i.consumed_at IS NOT NULL
    UNION ALL
    SELECT 1 FROM github_review_admissions j
    WHERE j.tenant_id=$1 AND j.task_id=r.task_id AND j.run_id=r.id
      AND j.workspace_id=t.workspace_id
    UNION ALL
    SELECT 1 FROM github_fix_admissions j
    WHERE j.tenant_id=$1 AND j.task_id=r.task_id AND j.run_id=r.id
      AND j.workspace_id=t.workspace_id
  )
ORDER BY r.id COLLATE "C"
LIMIT 101
