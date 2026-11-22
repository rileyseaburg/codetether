WITH clock AS (
    SELECT $2::timestamptz AS now,
           date_trunc('day', $2::timestamptz AT TIME ZONE 'UTC')
               AT TIME ZONE 'UTC' AS day_start
), due AS (
    SELECT l.id
    FROM perpetual_loops l CROSS JOIN clock c
    WHERE l.tenant_id = $1
      AND l.status IN ('running', 'budget_exhausted')
      AND (l.iterations_today_reset_at < c.day_start
           OR l.cost_today_reset_at < c.day_start)
    ORDER BY l.id
    LIMIT $3::integer
    FOR UPDATE OF l SKIP LOCKED
), changed AS (
    UPDATE perpetual_loops l
    SET iterations_today = CASE WHEN l.iterations_today_reset_at < c.day_start
                                THEN 0 ELSE l.iterations_today END,
        iterations_today_reset_at = CASE WHEN l.iterations_today_reset_at < c.day_start
                                         THEN c.now ELSE l.iterations_today_reset_at END,
        cost_today_cents = CASE WHEN l.cost_today_reset_at < c.day_start
                               THEN 0 ELSE l.cost_today_cents END,
        cost_today_reset_at = CASE WHEN l.cost_today_reset_at < c.day_start
                                  THEN c.now ELSE l.cost_today_reset_at END,
        status = CASE WHEN l.status = 'budget_exhausted'
                           AND l.cost_today_reset_at < c.day_start
                      THEN 'running' ELSE l.status END,
        updated_at = c.now
    FROM due CROSS JOIN clock c
    WHERE l.id = due.id AND l.tenant_id = $1
    RETURNING l.id
)
SELECT to_jsonb(changed) FROM changed
