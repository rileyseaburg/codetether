SELECT jsonb_build_object('rows', COALESCE(jsonb_agg(to_jsonb(q) ORDER BY provider,model,id), '[]'::jsonb))
FROM (
    SELECT id, provider, model, input_cost_per_m, output_cost_per_m,
           COALESCE(cache_read_cost_per_m,0) AS cache_read_cost_per_m,
           COALESCE(cache_write_cost_per_m,0) AS cache_write_cost_per_m,
           reasoning_cost_per_m
    FROM model_pricing WHERE is_active = TRUE AND ($1::text IS NULL OR provider=$1)
) q
