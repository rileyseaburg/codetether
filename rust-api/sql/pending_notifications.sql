SELECT jsonb_build_object('id',r.id)
FROM task_runs r JOIN tasks t ON t.id=r.task_id AND t.tenant_id=r.tenant_id
WHERE r.tenant_id=$1 AND r.{destination} IS NOT NULL AND r.{destination}<>'' AND ($2::text IS NULL OR r.{destination}=$2)
    AND r.status IN ('completed','failed','needs_input')
    AND COALESCE(r.{prefix}_attempts,0)<3
    AND (r.{prefix}_status='none'
        OR (r.{prefix}_status='failed' AND r.{prefix}_next_retry_at<=NOW())
        OR (r.{prefix}_status='pending' AND COALESCE(r.{prefix}_claimed_at,r.updated_at)<NOW()-INTERVAL '5 minutes'))
ORDER BY COALESCE(r.{prefix}_next_retry_at,r.{prefix}_claimed_at,r.created_at),r.id
LIMIT $3::integer
