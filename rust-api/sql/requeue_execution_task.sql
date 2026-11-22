UPDATE tasks SET status='pending',worker_id=NULL,result=NULL,error=NULL,
    started_at=NULL,completed_at=NULL,updated_at=$3::timestamptz,metadata=$4::jsonb,
    retry_available_at=$3::timestamptz+make_interval(secs=>$5::integer)
WHERE id=$1 AND tenant_id=$2
RETURNING jsonb_build_object('retry_available_at',retry_available_at)
