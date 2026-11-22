-- $1 execution ID, $2 verified nonempty tenant ID, $3 cancellation timestamp.
-- Execute in the caller's transaction and publish only after confirmed COMMIT.
-- Lock before classifying state, so a concurrent worker claim cannot be
-- overwritten using an earlier pending snapshot. Foreign/missing rows coincide.
WITH target AS MATERIALIZED (
    SELECT id, status FROM tasks
    WHERE id = $1 AND tenant_id = $2 AND $2 <> ''
    FOR UPDATE
), changed AS (
    UPDATE tasks AS task
    SET status = 'cancelled', completed_at = $3, updated_at = $3
    FROM target
    WHERE task.id = target.id AND task.tenant_id = $2
      AND target.status IN ('pending', 'assigned')
      AND NOT EXISTS (
          SELECT 1 FROM task_runs run WHERE run.task_id=target.id
            AND run.status IN ('queued', 'running')
            AND (run.status='running' OR (run.tenant_id IS NOT NULL AND run.tenant_id<>$2))
      )
    RETURNING task.id, to_jsonb(task) AS task
), cancelled_runs AS (
    UPDATE task_runs run SET status='cancelled', tenant_id=$2,
        completed_at=$3, updated_at=$3, lease_expires_at=NULL
    FROM changed WHERE run.task_id=changed.id AND run.status='queued'
        AND (run.tenant_id=$2 OR run.tenant_id IS NULL)
)
SELECT jsonb_build_object(
    'outcome', CASE
        WHEN EXISTS (SELECT 1 FROM changed) THEN 'cancelled'
        WHEN EXISTS (SELECT 1 FROM target) THEN 'not_cancelable'
        ELSE 'missing'
    END,
    'task', (SELECT task FROM changed)
)
