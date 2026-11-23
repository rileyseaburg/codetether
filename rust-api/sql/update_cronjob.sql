WITH changed AS (
    UPDATE cronjobs j SET name=c.name,description=c.description,
        cron_expression=c.cron_expression,timezone=c.timezone,
        enabled=c.enabled,task_template=c.task_template,next_run_at=c.next_run_at,
        updated_at=c.updated_at,scheduler_last_synced_at=NULL
    FROM jsonb_populate_record(NULL::cronjobs,$3::jsonb) c
    WHERE j.id::text=$1 AND j.tenant_id=$2
    RETURNING j.id
)
SELECT jsonb_build_object('id',id) FROM changed
