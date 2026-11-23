WITH claimed AS (
    UPDATE task_runs SET tenant_id=$5, lease_owner=$2,
        resume_attempt=CASE WHEN $6::boolean AND
            (status='queued' OR lease_owner IS DISTINCT FROM $2 OR lease_expires_at <= $3::timestamptz)
            THEN COALESCE(resume_attempt,0)+1 ELSE resume_attempt END,
        lease_expires_at=LEAST($3::timestamptz+make_interval(secs=>$4::integer),
            COALESCE(started_at,$3::timestamptz)+make_interval(secs=>COALESCE(task_timeout_seconds,600))),
        status='running',started_at=COALESCE(started_at,$3::timestamptz),last_heartbeat_at=$3::timestamptz,updated_at=$3::timestamptz
    WHERE id=$1 AND (tenant_id=$5 OR tenant_id IS NULL)
        AND (started_at IS NULL OR started_at+make_interval(secs=>COALESCE(task_timeout_seconds,600)) > $3::timestamptz)
    RETURNING GREATEST(0,FLOOR(EXTRACT(EPOCH FROM ($3::timestamptz-started_at))))::bigint AS elapsed_seconds,
        id AS run_id,task_id,user_id,tenant_id,dispatch_mode,task_timeout_seconds,
        github_issue_url,checkpoint,COALESCE(checkpoint_seq,0) AS checkpoint_seq,
        COALESCE(resume_attempt,0) AS resume_attempt,lease_owner,lease_expires_at,
        started_at+make_interval(secs=>COALESCE(task_timeout_seconds,600)) AS execution_deadline
) SELECT to_jsonb(claimed) FROM claimed
