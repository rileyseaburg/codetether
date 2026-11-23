WITH candidates AS MATERIALIZED (
    SELECT cursor, jsonb_build_object(
        'cursor',cursor,'output',output,'timestamp',timestamp,
        'worker_id',worker_id,'event',event) AS payload
    FROM task_output_chunks WHERE task_id=$1 AND cursor>$2::bigint
    ORDER BY cursor LIMIT $3::integer
), sized AS (
    SELECT cursor,payload,SUM(octet_length(payload::text)) OVER (ORDER BY cursor) AS bytes
    FROM candidates
)
SELECT CASE WHEN bytes<=2097152 THEN payload
    ELSE jsonb_build_object('cursor',cursor,'_over_limit',true) END
FROM sized ORDER BY cursor
