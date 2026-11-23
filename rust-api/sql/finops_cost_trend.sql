WITH bounds AS (SELECT ($3::timestamptz AT TIME ZONE 'UTC')::date AS today), history AS (
 SELECT snapshot_date::text AS date,SUM(request_count) AS requests,SUM(total_cost_micro_cents) AS cost_micro_cents,
 ROUND(SUM(total_cost_micro_cents)::numeric/1000000,4) AS cost_dollars,
 SUM(total_input_tokens::bigint+total_output_tokens::bigint) AS tokens
 FROM daily_cost_snapshots,bounds WHERE tenant_id=$1 AND snapshot_date>=today-$2::int AND snapshot_date<today GROUP BY snapshot_date
), live AS (
 SELECT today::text AS date,COUNT(*) AS requests,SUM(cost_micro_cents) AS cost_micro_cents,
 ROUND(SUM(cost_micro_cents)::numeric/1000000,4) AS cost_dollars,SUM(input_tokens::bigint+output_tokens::bigint) AS tokens
 FROM token_usage,bounds WHERE tenant_id=$1 AND created_at >= today::timestamp AT TIME ZONE 'UTC' AND created_at<=$3::timestamptz GROUP BY today
), combined AS (SELECT * FROM history UNION ALL SELECT * FROM live)
SELECT jsonb_build_object('rows',COALESCE(jsonb_agg(to_jsonb(combined) ORDER BY date),'[]'::jsonb)) FROM combined
