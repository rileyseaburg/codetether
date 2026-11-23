-- Keyset pages preserve identity/order. A marker prevents silently skipping an
-- oversized legacy message while bounding transferred JSON to 512 KiB.
WITH candidates AS MATERIALIZED (
    SELECT id,created_at,jsonb_build_object('id',id,'role',role,'content',content,
        'model',model,'tool_calls',tool_calls,'created_at',created_at) AS payload
    FROM session_messages
    WHERE session_id=$1 AND ($2::timestamptz IS NULL OR (created_at,id)>($2::timestamptz,$3))
    ORDER BY created_at,id LIMIT 100
), sized AS (
    SELECT *,octet_length(payload::text) AS bytes,
        sum(octet_length(payload::text)) OVER (ORDER BY created_at,id) AS running
    FROM candidates
)
SELECT CASE WHEN running<=524288 THEN payload ELSE jsonb_build_object('_too_large',true) END
FROM sized WHERE running-bytes<=524288 ORDER BY created_at,id
