WITH usage AS MATERIALIZED (
    SELECT * FROM token_usage WHERE tenant_id=$1
    AND created_at >= $2::timestamptz
    AND created_at < (($2::timestamptz AT TIME ZONE 'UTC') + INTERVAL '1 month') AT TIME ZONE 'UTC'
), totals AS (
    SELECT COUNT(*) AS request_count,
           COALESCE(SUM(input_tokens),0) AS input_tokens,
           COALESCE(SUM(output_tokens),0) AS output_tokens,
           COALESCE(SUM(reasoning_tokens),0) AS reasoning_tokens,
           COALESCE(SUM(cache_read_tokens),0) AS cache_read_tokens,
           COALESCE(SUM(cache_write_tokens),0) AS cache_write_tokens,
           COALESCE(SUM(cost_micro_cents),0)::numeric/1000000 AS cost_dollars,
           COALESCE(SUM(base_cost_micro_cents),0)::numeric/1000000 AS base_cost_dollars
    FROM usage
), models AS (
    SELECT provider, model, COUNT(*) AS request_count,
           SUM(input_tokens::numeric + output_tokens + COALESCE(reasoning_tokens,0)) AS total_tokens,
           SUM(cost_micro_cents)::numeric/1000000 AS cost_dollars
    FROM usage GROUP BY provider, model
)
SELECT jsonb_build_object(
    'tenant_id', t.id, 'month', to_char($2::timestamptz AT TIME ZONE 'UTC', 'YYYY-MM') || '-01T00:00:00+00:00',
    'billing_model', t.billing_model,
    'balance_dollars', COALESCE(t.token_balance_micro_cents,0)::numeric/1000000,
    'monthly_limit_dollars', t.monthly_spend_limit_cents::numeric/100,
    'totals', (SELECT to_jsonb(totals) FROM totals),
    'by_model', (SELECT COALESCE(jsonb_agg(to_jsonb(models) ORDER BY cost_dollars DESC,provider,model),'[]'::jsonb) FROM models)
) FROM tenants t WHERE t.id=$1
