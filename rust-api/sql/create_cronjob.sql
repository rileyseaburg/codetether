WITH inserted AS (
    INSERT INTO cronjobs(id,tenant_id,user_id,name,description,cron_expression,
        task_template,timezone,enabled,next_run_at,created_at,updated_at)
    SELECT id,tenant_id,user_id,name,description,cron_expression,
        task_template,timezone,enabled,next_run_at,created_at,updated_at
    FROM jsonb_populate_record(NULL::cronjobs,$1::jsonb)
    RETURNING id
)
SELECT jsonb_build_object('id',id) FROM inserted
