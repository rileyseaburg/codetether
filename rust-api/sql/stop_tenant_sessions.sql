-- The caller holds the tenant admission lock. Lock tasks before runs, as in
-- execution_finish. Never mark an unacknowledged execution terminal.
WITH owned AS MATERIALIZED (
    SELECT id, worker_id FROM tasks
    WHERE tenant_id = $1 AND status = 'running' AND worker_id IS NOT NULL
    ORDER BY id FOR UPDATE
), running AS (
    SELECT r.task_id, r.id, r.lease_owner, COALESCE(r.resume_attempt,0) AS attempt
    FROM owned t JOIN task_runs r ON r.task_id = t.id AND r.lease_owner = t.worker_id
    WHERE r.tenant_id = $1 AND r.status = 'running'
    ORDER BY r.id FOR UPDATE OF r
), requested AS (
    INSERT INTO execution_cancellation_requests(id,tenant_id,task_id,run_id,worker_id,resume_attempt)
    SELECT gen_random_uuid()::text,$1,task_id,id,lease_owner,attempt FROM running
    ON CONFLICT (tenant_id,run_id,resume_attempt) DO NOTHING RETURNING id
), stopped AS (
    UPDATE sessions s SET worker_status = 'stopped', updated_at = clock_timestamp()
    WHERE (s.tenant_id = $1 OR s.tenant_id IS NULL)
      AND ((s.workspace_id IS NULL AND s.tenant_id = $1) OR EXISTS (
          SELECT 1 FROM workspaces w WHERE w.id = s.workspace_id AND w.tenant_id = $1))
      AND COALESCE(s.worker_status,'') NOT IN ('completed','terminated','cancelled','failed','stopped')
    RETURNING id
)
SELECT jsonb_build_object('sessions_changed',(SELECT count(*) FROM stopped),
                          'cancellations_requested',(SELECT count(*) FROM requested))
