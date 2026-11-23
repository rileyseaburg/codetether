WITH bounds AS (SELECT $4::timestamptz AS finish, $4::timestamptz-$3::int*INTERVAL '1 day' AS start),
counts AS (
 SELECT e.event_type, COUNT(DISTINCT e.anonymous_id) AS count
 FROM analytics_events e CROSS JOIN bounds b
 WHERE e.tenant_id=$1 AND $2::jsonb ? e.event_type
 AND e.event_time>=b.start AND e.event_time<=b.finish GROUP BY e.event_type
)
SELECT jsonb_build_object('date_range_start',b.start,'date_range_end',b.finish,
 'counts',COALESCE((SELECT jsonb_object_agg(event_type,count) FROM counts),'{}'::jsonb)) FROM bounds b
