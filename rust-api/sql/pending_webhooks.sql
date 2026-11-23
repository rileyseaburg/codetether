SELECT jsonb_build_object('id',r.id)
FROM task_runs r JOIN tasks t ON t.id=r.task_id AND t.tenant_id=r.tenant_id
WHERE r.tenant_id=$1 AND r.notify_webhook_url=$2
    AND r.status IN ('completed','failed','needs_input')
    AND COALESCE(r.webhook_attempts,0)<3
    AND (r.webhook_status='none'
        OR (r.webhook_status='failed' AND r.webhook_next_retry_at<=NOW())
        OR (r.webhook_status='pending' AND COALESCE(r.webhook_claimed_at,r.updated_at)<NOW()-INTERVAL '5 minutes'))
ORDER BY COALESCE(r.webhook_next_retry_at,r.webhook_claimed_at,r.created_at),r.id
LIMIT $3::integer
