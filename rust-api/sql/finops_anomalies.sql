WITH bounds AS (
 SELECT ($3::timestamptz AT TIME ZONE 'UTC')::date AS today,
 COALESCE(NULLIF(anomaly_sensitivity,0),2)::numeric AS sensitivity FROM tenants WHERE id=$1
), history AS MATERIALIZED (
 SELECT s.* FROM daily_cost_snapshots s,bounds WHERE tenant_id=$1 AND snapshot_date>=today-$2::int AND snapshot_date<today
), daily AS (
 SELECT snapshot_date,SUM(total_cost_micro_cents)::numeric AS cost,SUM(request_count)::numeric AS requests FROM history GROUP BY snapshot_date
), baseline AS (
 SELECT COUNT(*) AS days,AVG(cost) AS cost_mean,STDDEV_POP(cost) AS cost_std,AVG(requests) AS req_mean,STDDEV_POP(requests) AS req_std FROM daily
), usage AS MATERIALIZED (
 SELECT u.* FROM token_usage u,bounds WHERE tenant_id=$1 AND created_at>=today::timestamp AT TIME ZONE 'UTC' AND created_at<=$3::timestamptz
), current AS (
 SELECT COALESCE(SUM(cost_micro_cents),0)::numeric AS cost,COUNT(*)::numeric AS requests FROM usage
), comparisons AS (
 SELECT *, (cost-cost_mean)/NULLIF(cost_std,0) AS cost_deviation,(requests-req_mean)/NULLIF(req_std,0) AS req_deviation
 FROM baseline,current,bounds WHERE days>=3
), model_usage AS (
 SELECT provider,model,SUM(cost_micro_cents)::numeric AS cost FROM usage GROUP BY provider,model
), model_baseline AS (
 SELECT provider,model,AVG(total_cost_micro_cents)::numeric AS cost FROM history GROUP BY provider,model
), anomalies AS (
 SELECT 'cost_jump'::text AS anomaly_type,CASE WHEN cost_deviation>3 THEN 'critical' ELSE 'warning' END AS severity,NULL::text AS model,NULL::text AS provider,
 'Daily cost is '||ROUND(cost_deviation,1)||'x standard deviations above average. $'||ROUND(cost/1000000,2)||' vs avg $'||ROUND(cost_mean/1000000,2)||'.' AS description,
 cost_mean/1000000 AS expected_value,cost/1000000 AS actual_value,cost_deviation AS deviation_factor
 FROM comparisons WHERE cost_std>0 AND cost>cost_mean+sensitivity*cost_std
 UNION ALL
 SELECT 'volume_spike','warning',NULL,NULL,'Request volume is '||ROUND(req_deviation,1)||'x std devs above average. '||requests||' requests vs avg '||ROUND(req_mean)||'.',req_mean,requests,req_deviation
 FROM comparisons WHERE req_std>0 AND requests>req_mean+sensitivity*req_std
 UNION ALL
 SELECT 'rate_spike','warning',u.model,u.provider,u.provider||'/'||u.model||' cost is '||ROUND(u.cost/NULLIF(b.cost,0),1)||'x the daily average.',b.cost/1000000,u.cost/1000000,u.cost/NULLIF(b.cost,0)
 FROM model_usage u JOIN model_baseline b USING(provider,model) CROSS JOIN bounds CROSS JOIN baseline
 WHERE baseline.days>=3 AND b.cost>0 AND u.cost>b.cost*(1+sensitivity)
), alerts AS (
 INSERT INTO cost_alerts(tenant_id,alert_type,severity,title,message,actual_value,metadata)
 SELECT $1,'anomaly',severity,'Cost anomaly: '||anomaly_type,description,actual_value,jsonb_build_object('model',model,'provider',provider,'expected_value',expected_value)
 FROM anomalies a WHERE severity='critical' AND NOT EXISTS(SELECT 1 FROM cost_alerts WHERE tenant_id=$1 AND alert_type='anomaly' AND title='Cost anomaly: '||a.anomaly_type AND created_at>NOW()-INTERVAL '1 hour') RETURNING id
)
SELECT jsonb_build_object('rows',COALESCE(jsonb_agg(to_jsonb(anomalies) ORDER BY CASE anomaly_type WHEN 'cost_jump' THEN 1 WHEN 'volume_spike' THEN 2 ELSE 3 END,provider,model),'[]'::jsonb)) FROM anomalies
