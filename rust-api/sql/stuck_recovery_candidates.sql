SELECT jsonb_build_object('id',t.id)
FROM tasks t LEFT JOIN workers w ON w.worker_id=t.worker_id
WHERE t.tenant_id=$1 AND (
 (t.status='running'
 AND t.started_at<$2::timestamptz-make_interval(secs=>$3::integer)
 AND COALESCE(t.updated_at,t.started_at)<$2::timestamptz-make_interval(secs=>$3::integer)
 AND (w.worker_id IS NULL OR (w.tenant_id=$1 AND w.last_seen<$2::timestamptz-make_interval(secs=>$3::integer))))
 OR (t.status IN ('pending','assigned') AND EXISTS (
   SELECT 1 FROM task_runs r WHERE r.task_id=t.id
   AND (r.tenant_id=$1 OR r.tenant_id IS NULL)
   AND r.status='queued' AND r.lease_owner IS NULL
   AND r.deadline_at <= $2::timestamptz
 ))
)
ORDER BY COALESCE(t.started_at,t.created_at),t.id LIMIT $4::integer
