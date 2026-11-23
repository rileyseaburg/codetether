WITH latest AS (
    SELECT * FROM marketing_playbook_runs ORDER BY started_at DESC,id DESC LIMIT 1
), daily AS (
    SELECT COALESCE(jsonb_object_agg(playbook,executions),'{}'::jsonb) AS counts
    FROM marketing_playbook_daily_runs
    WHERE run_day=($1::timestamptz AT TIME ZONE 'UTC')::date
      AND playbook IN ('roas_recovery','conversion_spike','creative_refresh')
)
SELECT jsonb_build_object(
    'total_executions',(SELECT count(*) FROM marketing_playbook_runs),
    'unfinished_runs',(SELECT count(*) FROM marketing_playbook_runs WHERE status IN ('admitted','running','unknown')),
    'executions_today',(SELECT counts FROM daily),
    'last_execution',(SELECT CASE WHEN COALESCE(octet_length(result::text),0)>950000 THEN NULL
        ELSE COALESCE(result,jsonb_build_object('id',id,'playbook',playbook,
            'started_at',started_at,'completed_at',completed_at,'success',false))
            ||jsonb_build_object('status',status) END FROM latest),
    'too_large',COALESCE((SELECT COALESCE(octet_length(result::text),0)>950000 FROM latest),false)
)
