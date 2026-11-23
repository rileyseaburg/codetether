SELECT CASE WHEN sum(octet_length(to_jsonb(r)::text)) OVER ()>900000
 THEN jsonb_build_object('oversized',true) ELSE to_jsonb(r) END
FROM (
 SELECT id, prd, workspace_id, model, status, max_iterations, current_iteration,
        run_mode, max_parallel, story_results, logs, error, created_at, started_at, completed_at
 FROM ralph_runs
 WHERE tenant_id=$1 AND ($2::text IS NULL OR id=$2)
   AND ($3::text IS NULL OR status=$3)
 ORDER BY created_at DESC, id DESC
 LIMIT $4::int
) r
