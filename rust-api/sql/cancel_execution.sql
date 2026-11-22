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
    RETURNING to_jsonb(task) AS task
)
SELECT jsonb_build_object(
    'outcome', CASE
        WHEN EXISTS (SELECT 1 FROM changed) THEN 'cancelled'
        WHEN EXISTS (SELECT 1 FROM target) THEN 'not_cancelable'
        ELSE 'missing'
    END,
    'task', (SELECT task FROM changed)
)
