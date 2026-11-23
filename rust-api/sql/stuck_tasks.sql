WITH selected AS (
 SELECT id,workspace_id,title,status,priority,worker_id,started_at,created_at,
 EXTRACT(EPOCH FROM ($2::timestamptz-started_at))::bigint AS stuck_seconds,
 CASE WHEN metadata->>'attempts' ~ '^[0-9]{1,9}$' THEN (metadata->>'attempts')::integer ELSE 1 END AS attempts,error
 FROM tasks WHERE tenant_id=$1 AND status='running'
 AND started_at<$2::timestamptz-make_interval(secs=>$3::integer)
 ORDER BY started_at,id LIMIT $4::integer OFFSET $5::integer
)
SELECT CASE WHEN octet_length(to_jsonb(s)::text)>65536 THEN '{"oversized":true}'::jsonb ELSE to_jsonb(s) END
FROM selected s ORDER BY started_at,id
