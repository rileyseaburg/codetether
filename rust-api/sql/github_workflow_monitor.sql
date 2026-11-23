-- Tenant is mandatory even for administrators. Joins cannot expose a worker
-- or run belonging to another tenant. All panes share one database snapshot.
WITH matching AS NOT MATERIALIZED (
 SELECT t.*, COALESCE(t.metadata->>'repo',t.metadata->>'github_repo') AS repo,
   COALESCE(t.metadata->>'issue_number',t.metadata->>'pr_number') AS issue_pr,
   t.metadata->>'github_issue_url' AS url,
   t.metadata->>'target_worker_id' AS target_worker_id,
   t.metadata->>'target_agent_name' AS target_agent_name
 FROM tasks t WHERE t.tenant_id=$1
 AND (t.metadata->>'source'='github-app' OR t.metadata ? 'github_installation_id' OR t.metadata ? 'github_issue_url')
 AND (jsonb_array_length($2::jsonb)=0 OR $2::jsonb ? COALESCE(t.metadata->>'repo',t.metadata->>'github_repo'))
), incomplete AS (
 SELECT m.*, w.name AS worker_name,w.status AS worker_status,w.last_seen AS worker_last_seen
 FROM matching m LEFT JOIN workers w ON w.worker_id=m.target_worker_id AND w.tenant_id=m.tenant_id
 WHERE m.status IN ('pending','running','failed')
), counted AS (
 SELECT i.*, COUNT(*) OVER(PARTITION BY repo,issue_pr,url,status) AS status_count,
 COUNT(*) OVER(PARTITION BY repo,issue_pr,url,agent_type) AS agent_count FROM incomplete i
), workflows AS (
 SELECT repo,issue_pr,url,COUNT(*) AS incomplete_count,
 COUNT(*) FILTER(WHERE status='pending') AS pending_count,
 COUNT(*) FILTER(WHERE status='running') AS running_count,
 COUNT(*) FILTER(WHERE status='failed') AS failed_count,
 COUNT(*) FILTER(WHERE status='pending' AND (COALESCE(target_worker_id,'')='' OR worker_name IS NULL)) AS unscoped_pending_count,
 COUNT(*) FILTER(WHERE status='pending' AND COALESCE(target_worker_id,'')<>'' AND worker_name IS NOT NULL AND (worker_last_seen IS NULL OR worker_last_seen<$4::timestamptz-INTERVAL '15 minutes')) AS stale_pending_count,
 jsonb_object_agg(status,status_count) AS status_counts,
 jsonb_object_agg(COALESCE(agent_type,'unknown'),agent_count) AS agent_counts,
 MAX(updated_at) AS last_update, LEFT(STRING_AGG(DISTINCT COALESCE(error,''),' | '),600) AS errors
 FROM counted GROUP BY repo,issue_pr,url
 ORDER BY MAX(updated_at) DESC NULLS LAST,repo,issue_pr,url LIMIT $3::int
), task_rows AS (
 SELECT id,status,title,agent_type,priority,created_at,updated_at,started_at,completed_at,
 worker_id,workspace_id,dispatch_mode,COALESCE(metadata,'{}'::jsonb) AS metadata,error,
 repo,issue_pr,url,target_worker_id,target_agent_name,worker_name,worker_status,worker_last_seen,
 CASE WHEN COALESCE(target_worker_id,'')='' THEN 'unscoped_or_missing_target'
 WHEN COALESCE(worker_name,'')='' THEN 'missing_worker'
 WHEN worker_last_seen IS NULL OR worker_last_seen<$4::timestamptz-INTERVAL '15 minutes' THEN 'stale_worker'
 ELSE 'active_worker' END AS route_state
 FROM incomplete ORDER BY updated_at DESC NULLS LAST,id LIMIT $3::int
), run_rows AS (
 SELECT r.id AS run_id,r.task_id,r.status,r.dispatch_mode,r.lease_owner,r.created_at,r.updated_at,
 r.started_at,r.completed_at,r.lease_expires_at,r.last_error,t.title,t.status AS task_status,t.repo,t.issue_pr,t.url
 FROM task_runs r JOIN matching t ON t.id=r.task_id AND r.tenant_id=t.tenant_id
 WHERE r.status NOT IN ('completed','cancelled')
 ORDER BY r.updated_at DESC NULLS LAST,r.id LIMIT $3::int
), counts AS (
 SELECT repo,status,COUNT(*) AS count FROM matching GROUP BY repo,status ORDER BY repo,status LIMIT 1001
)
SELECT jsonb_build_object(
 'generated_at',$4::timestamptz,'repos',$2::jsonb,
 'counts',COALESCE((SELECT jsonb_agg(to_jsonb(c)) FROM counts c),'[]'::jsonb),
 'workflows',COALESCE((SELECT jsonb_agg(to_jsonb(w)) FROM workflows w),'[]'::jsonb),
 'tasks',COALESCE((SELECT jsonb_agg(to_jsonb(t)) FROM task_rows t),'[]'::jsonb),
 'runs',COALESCE((SELECT jsonb_agg(to_jsonb(r)) FROM run_rows r),'[]'::jsonb)
)
