SELECT jsonb_build_object('task_id',t.id,'run_id',r.id,
    'model_ref',COALESCE(r.model_ref,t.metadata->>'model_ref',t.model))
FROM task_runs r
JOIN tasks t ON t.id=r.task_id AND t.tenant_id=$2
JOIN tenants tenant ON tenant.id=t.tenant_id AND NOT tenant.sessions_stopped
JOIN workers w ON w.worker_id=$1 AND w.tenant_id=$2 AND w.status='active'
WHERE (r.tenant_id=$2 OR r.tenant_id IS NULL)
    AND t.status IN ('pending','assigned','running')
    AND r.status IN ('queued','running')
    AND (r.status <> 'queued' OR r.deadline_at IS NULL OR r.deadline_at > $3::timestamptz)
    AND (r.lease_owner IS NULL OR r.lease_expires_at <= $3::timestamptz)
    AND (t.retry_available_at IS NULL OR t.retry_available_at <= $3::timestamptz)
    AND (r.started_at IS NULL OR r.started_at+make_interval(secs=>COALESCE(r.task_timeout_seconds,600)) > $3::timestamptz)
    AND COALESCE(r.task_timeout_seconds,600) BETWEEN 1 AND 604800
    AND COALESCE(NULLIF(r.target_agent_name,''),t.metadata->>'target_agent_name','') IN ('',w.name)
    AND COALESCE(t.metadata->>'target_worker_id','') IN ('',$1)
    AND COALESCE(NULLIF(r.required_capabilities,'null'::jsonb),NULLIF(t.metadata->'required_capabilities','null'::jsonb),'[]'::jsonb) <@ $4::jsonb
    AND (COALESCE(r.model_ref,t.metadata->>'model_ref',t.model,'')=''
        OR $5::jsonb ? COALESCE(r.model_ref,t.metadata->>'model_ref',t.model))
ORDER BY t.priority DESC NULLS LAST,
    CASE WHEN $6::boolean THEN t.created_at END ASC NULLS LAST,
    CASE WHEN NOT $6::boolean THEN t.created_at END DESC NULLS LAST,
    t.id, r.id
LIMIT 128
