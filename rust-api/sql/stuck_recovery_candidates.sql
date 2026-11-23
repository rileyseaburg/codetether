SELECT jsonb_build_object('id',t.id)
FROM tasks t LEFT JOIN workers w ON w.worker_id=t.worker_id
WHERE t.tenant_id=$1 AND t.status='running'
 AND t.started_at<$2::timestamptz-make_interval(secs=>$3::integer)
 AND COALESCE(t.updated_at,t.started_at)<$2::timestamptz-make_interval(secs=>$3::integer)
 AND (w.worker_id IS NULL OR (w.tenant_id=$1 AND w.last_seen<$2::timestamptz-make_interval(secs=>$3::integer)))
ORDER BY t.started_at,t.id LIMIT $4::integer
