WITH job AS (
    SELECT id FROM cronjobs WHERE deletion_requested_at IS NULL AND id::text=$1 AND tenant_id=$2
), page AS MATERIALIZED (
    SELECT r.id,r.cronjob_id,r.status,r.started_at,r.completed_at,
           r.duration_ms,r.output,r.error_message,r.task_id,r.created_at
    FROM cronjob_runs r JOIN job j ON j.id=r.cronjob_id
    WHERE r.tenant_id=$2
    ORDER BY r.started_at DESC NULLS LAST,r.id
    LIMIT $3::integer OFFSET $4::bigint
), packed AS MATERIALIZED (
    SELECT to_jsonb(p) AS item,p.started_at,p.id FROM page p
)
SELECT CASE WHEN (SELECT COALESCE(sum(octet_length(item::text)),0) FROM packed)>900000
    THEN jsonb_build_object('too_large',true)
    ELSE jsonb_build_object(
        'items',(SELECT COALESCE(jsonb_agg(item ORDER BY started_at DESC NULLS LAST,id),'[]'::jsonb) FROM packed),
        'total',(SELECT count(*) FROM cronjob_runs r WHERE r.cronjob_id=job.id AND r.tenant_id=$2),
        'page',$5::integer,'page_size',$3::integer)
    END
FROM job
