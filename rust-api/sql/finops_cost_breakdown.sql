WITH grouped AS (
 SELECT CASE $4::text
 WHEN 'model' THEN provider||'/'||model
 WHEN 'user' THEN COALESCE(user_id,'unattributed')
 WHEN 'project' THEN COALESCE(project_id,'default')
 WHEN 'environment' THEN COALESCE(environment,'production')
 WHEN 'day' THEN (created_at AT TIME ZONE 'UTC')::date::text END AS dimension,
 COUNT(*) AS request_count,SUM(input_tokens) AS input_tokens,SUM(output_tokens) AS output_tokens,
 SUM(cost_micro_cents) AS cost_micro_cents,ROUND(SUM(cost_micro_cents)::numeric/1000000,2) AS cost_dollars
 FROM token_usage WHERE tenant_id=$1 AND created_at >= $3::timestamptz-$2::int*INTERVAL '1 day' AND created_at <= $3::timestamptz
 GROUP BY 1
)
SELECT jsonb_build_object('rows',COALESCE(jsonb_agg(to_jsonb(grouped) ORDER BY cost_micro_cents DESC,dimension),'[]'::jsonb)) FROM grouped
