WITH usage AS MATERIALIZED (
 SELECT * FROM token_usage WHERE tenant_id=$1 AND created_at>=$3::timestamptz-$2::int*INTERVAL '1 day' AND created_at<=$3::timestamptz
), alternatives(model,alternative) AS (VALUES
 ('claude-opus-4-6','claude-sonnet-4'),('claude-opus-4-5','claude-sonnet-4'),
 ('gpt-5.2','gpt-4.1'),('gpt-4.1','gpt-4.1-mini'),('gpt-4o','gpt-4o-mini'),('o3','o3-mini'),
 ('gemini-3-pro','gemini-2.5-flash'),('gemini-2.5-pro','gemini-2.5-flash')
), model_usage AS (
 SELECT provider,model,COUNT(*) AS requests,SUM(cost_micro_cents)::numeric AS cost,AVG(output_tokens) AS output FROM usage GROUP BY provider,model
), comparisons AS (
 SELECT u.*,a.alternative,1-p.output_cost_per_m/NULLIF(c.output_cost_per_m,0) AS saving
 FROM model_usage u JOIN alternatives a ON a.model=u.model
 JOIN model_pricing c ON c.provider=u.provider AND c.model=u.model AND c.is_active
 CROSS JOIN LATERAL (SELECT output_cost_per_m FROM model_pricing WHERE model=a.alternative AND is_active AND provider IN ('anthropic','openai','google','azure-anthropic') ORDER BY CASE provider WHEN 'anthropic' THEN 1 WHEN 'openai' THEN 2 WHEN 'google' THEN 3 ELSE 4 END LIMIT 1) p
 WHERE u.output<500 AND c.output_cost_per_m>0 AND p.output_cost_per_m>=0
), cache AS (
 SELECT SUM(input_tokens)::numeric AS input,COALESCE(SUM(cache_read_tokens),0)::numeric AS reads,SUM(cost_micro_cents)::numeric AS cost,COUNT(*) AS requests
 FROM usage WHERE provider IN ('anthropic','azure-anthropic')
), percentile AS (
 SELECT percentile_cont(0.95) WITHIN GROUP(ORDER BY cost_micro_cents) AS p95 FROM usage
), outliers AS (
 SELECT COUNT(*) AS requests,SUM(cost_micro_cents)::numeric AS cost,p95 FROM usage,percentile WHERE cost_micro_cents>p95*3 GROUP BY p95
), recommendations AS (
 SELECT 'model_downgrade' AS type,'Switch '||model||' → '||alternative||' for short outputs' AS title,
 requests||' requests used '||model||' with avg output of '||ROUND(output)||' tokens. '||alternative||' handles short outputs well at '||ROUND(saving*100)||'% lower cost.' AS description,
 ROUND(saving*100,1) AS percent,TRUNC(cost*saving/10000)::int AS cents,model AS current_model,alternative AS suggested_model,
 jsonb_build_object('request_count',requests,'avg_output_tokens',ROUND(output),'current_monthly_cost_dollars',cost/1000000) AS evidence
 FROM comparisons WHERE saving>0.2
 UNION ALL
 SELECT 'cache_optimization','Enable prompt caching for Anthropic models',
 'Only '||ROUND(reads/NULLIF(input,0)*100,1)||'% of input tokens are cache hits across '||requests||' requests. Enabling prompt caching for system prompts and repeated context can reduce input costs by ~15%.',
 15,TRUNC(cost*0.15/10000)::int,NULL,NULL,jsonb_build_object('cache_hit_rate',ROUND(reads/NULLIF(input,0)*100,1),'total_input_tokens',input,'request_count',requests)
 FROM cache WHERE input>10000 AND reads/NULLIF(input,0)<0.1 AND requests>20
 UNION ALL
 SELECT 'prompt_reduction','Reduce high-cost outlier requests',
 requests||' requests exceeded 3x the 95th percentile cost. These outliers cost $'||ROUND(cost/1000000,2)||' total. Consider setting max token limits or splitting large prompts.',
 10,TRUNC(cost*0.5/10000)::int,NULL,NULL,jsonb_build_object('outlier_count',requests,'outlier_cost_dollars',cost/1000000,'p95_cost_dollars',p95/1000000)
 FROM outliers WHERE requests>5
), inserted AS (
 INSERT INTO cost_recommendations(tenant_id,recommendation_type,title,description,estimated_savings_percent,estimated_savings_cents,current_model,suggested_model,evidence)
 SELECT $1,type,title,description,percent,cents,current_model,suggested_model,evidence FROM recommendations
 RETURNING id,recommendation_type,title,estimated_savings_percent,estimated_savings_cents
)
SELECT jsonb_build_object('generated_count',COUNT(*),'recommendations',COALESCE(jsonb_agg(jsonb_build_object('type',recommendation_type,'title',title,'estimated_savings_percent',estimated_savings_percent,'estimated_savings_dollars',estimated_savings_cents::numeric/100) ORDER BY id),'[]'::jsonb)) FROM inserted
