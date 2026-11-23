WITH filtered AS MATERIALIZED (
    SELECT j.* FROM cronjobs j WHERE deletion_requested_at IS NULL AND tenant_id=$1
      AND ($2::text IS NULL OR id::text=$2)
      AND (NOT $3::boolean OR enabled)
), page AS MATERIALIZED (
    SELECT * FROM filtered ORDER BY created_at DESC NULLS LAST,id
    LIMIT $4::integer OFFSET $5::bigint
), packed AS MATERIALIZED (
    SELECT id,created_at,jsonb_build_object(
        'id',id,'tenant_id',tenant_id,'user_id',user_id,'name',name,
        'description',description,'cron_expression',cron_expression,
        'task_template',task_template,'timezone',timezone,'enabled',enabled,
        'last_run_at',last_run_at,'next_run_at',next_run_at,'run_count',run_count,
        'error_count',COALESCE(to_jsonb(p)->'error_count','0'::jsonb),
        'created_at',created_at,'updated_at',updated_at,'execution_backend',$7::text,
        'scheduler_namespace',to_jsonb(p)->'scheduler_namespace',
        'scheduler_resource_name',to_jsonb(p)->'scheduler_resource_name',
        'scheduler_last_synced_at',to_jsonb(p)->'scheduler_last_synced_at'
    ) AS item FROM page p
)
SELECT CASE WHEN (SELECT COALESCE(sum(octet_length(item::text)),0) FROM packed)>900000
    THEN jsonb_build_object('too_large',true)
    ELSE jsonb_build_object(
        'items',(SELECT COALESCE(jsonb_agg(item ORDER BY created_at DESC NULLS LAST,id),'[]'::jsonb) FROM packed),
        'total',(SELECT count(*) FROM filtered),'page',$6::integer,'page_size',$4::integer)
    END
