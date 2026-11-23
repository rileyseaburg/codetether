WITH updated AS (
    INSERT INTO model_pricing(provider, model, input_cost_per_m, output_cost_per_m,
        cache_read_cost_per_m, cache_write_cost_per_m, reasoning_cost_per_m)
    VALUES ($1,$2,$3::numeric,$4::numeric,$5::numeric,$6::numeric,$7::numeric)
    ON CONFLICT (provider,model) DO UPDATE SET
        input_cost_per_m=EXCLUDED.input_cost_per_m,
        output_cost_per_m=EXCLUDED.output_cost_per_m,
        cache_read_cost_per_m=EXCLUDED.cache_read_cost_per_m,
        cache_write_cost_per_m=EXCLUDED.cache_write_cost_per_m,
        reasoning_cost_per_m=EXCLUDED.reasoning_cost_per_m,
        updated_at=NOW()
    RETURNING provider, model
)
SELECT jsonb_build_object('status','ok','provider',provider,'model',model) FROM updated
