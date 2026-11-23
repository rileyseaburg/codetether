SELECT jsonb_build_object('run',i.run_id,'metadata',i.admission_metadata)
FROM github_mention_inbox i
WHERE i.tenant_id=$1 AND i.installation_id=$2::bigint AND i.repository=$3
  AND i.workspace_id=$4 AND i.task_id=$5 AND i.consumed_at IS NOT NULL
UNION ALL
SELECT jsonb_build_object('run',j.run_id,'metadata',i.admission_metadata->'post_clone_task'->'metadata')
FROM github_mention_inbox i
JOIN post_clone_admissions j ON j.parent_task_id=i.task_id AND j.tenant_id=i.tenant_id AND j.workspace_id=i.workspace_id
WHERE i.tenant_id=$1 AND i.installation_id=$2::bigint AND i.repository=$3
  AND i.workspace_id=$4 AND j.task_id=$5 AND i.consumed_at IS NOT NULL
UNION ALL
SELECT jsonb_build_object('run',j.run_id,'metadata',j.metadata)
FROM github_review_admissions j
WHERE j.tenant_id=$1 AND j.installation_id=$2::bigint AND j.repository=$3 AND j.workspace_id=$4 AND j.task_id=$5
UNION ALL
SELECT jsonb_build_object('run',j.run_id,'metadata',j.metadata)
FROM github_fix_admissions j
WHERE j.tenant_id=$1 AND j.installation_id=$2::bigint AND j.repository=$3 AND j.workspace_id=$4 AND j.task_id=$5
