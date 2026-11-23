WITH grouped AS MATERIALIZED (
 SELECT event_type,count(*) AS count,COALESCE(sum(value_dollars),0) AS total_value,
 COALESCE(avg(value_dollars),0) AS avg_value,
 count(*) FILTER (WHERE funnel_forwarded) AS funnel_tracked,
 count(*) FILTER (WHERE google_forwarded) AS google_tracked
 FROM conversion_events WHERE created_at >= $2::timestamptz-make_interval(days=>$1::integer)
 GROUP BY event_type
), packed AS MATERIALIZED (SELECT *,to_jsonb(g) AS item FROM grouped g)
SELECT CASE WHEN (SELECT COALESCE(sum(octet_length(item::text)),0) FROM packed)>900000
 THEN jsonb_build_object('too_large',true)
 ELSE jsonb_build_object('period_days',$1::integer,
 'by_type',(SELECT COALESCE(jsonb_agg(item ORDER BY count DESC,event_type),'[]'::jsonb) FROM packed),
 'total_conversions',(SELECT COALESCE(sum(count),0) FROM grouped),
 'total_value',(SELECT COALESCE(sum(total_value),0) FROM grouped)) END
