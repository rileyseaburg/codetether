WITH bounds AS (
 SELECT ($2::timestamptz AT TIME ZONE 'UTC')::date AS today,
 date_trunc('month',$2::timestamptz AT TIME ZONE 'UTC')::date AS start
), dates AS (
 SELECT *, (start+INTERVAL '1 month')::date-start AS days_in_month,today-start+1 AS elapsed FROM bounds
), historical AS (
 SELECT snapshot_date AS day,SUM(total_cost_micro_cents)::numeric AS cost
 FROM daily_cost_snapshots,dates WHERE tenant_id=$1 AND snapshot_date>=start AND snapshot_date<today GROUP BY snapshot_date
), live AS (
 SELECT today AS day,SUM(cost_micro_cents)::numeric AS cost FROM token_usage,dates
 WHERE tenant_id=$1 AND created_at>=today::timestamp AT TIME ZONE 'UTC' AND created_at<=$2::timestamptz
 GROUP BY today HAVING SUM(cost_micro_cents)!=0
), costs AS (SELECT * FROM historical UNION ALL SELECT * FROM live), ranked AS (
 SELECT *,row_number() OVER(ORDER BY day) AS position,COUNT(*) OVER() AS size FROM costs
), stats AS (
 SELECT COUNT(*) AS count,COALESCE(AVG(cost),0) AS average,
 AVG(cost) FILTER(WHERE position<=size/2) AS first_average,
 AVG(cost) FILTER(WHERE position>size/2) AS second_average FROM ranked
), previous AS (
 SELECT COALESCE(SUM(total_cost_micro_cents),0)::numeric AS cost FROM daily_cost_snapshots,dates
 WHERE tenant_id=$1 AND snapshot_date>=start-INTERVAL '1 month' AND snapshot_date<start
)
SELECT jsonb_build_object('tenant_id',$1::text,'period','monthly',
 'projected_cost_dollars',average*days_in_month/1000000,
 'daily_average_dollars',average/1000000,'days_in_period',days_in_month,'days_elapsed',elapsed,
 'confidence',CASE WHEN count=0 THEN 'low' WHEN elapsed>=14 THEN 'high' WHEN elapsed>=7 THEN 'medium' ELSE 'low' END,
 'trend',CASE WHEN count<3 THEN 'stable' WHEN second_average>first_average*1.15 THEN 'increasing' WHEN second_average<first_average*0.85 THEN 'decreasing' ELSE 'stable' END,
 'pct_change_vs_last_period',CASE WHEN count>0 AND previous.cost>0 THEN ROUND((average*days_in_month-previous.cost)/previous.cost*100,1) ELSE NULL END)
FROM dates,stats,previous
