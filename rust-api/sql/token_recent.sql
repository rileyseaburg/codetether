SELECT jsonb_build_object('rows', COALESCE(jsonb_agg(to_jsonb(q) ORDER BY created_at DESC, id DESC), '[]'::jsonb))
FROM (
    SELECT id, user_id, provider, model, input_tokens, output_tokens,
           reasoning_tokens, cache_read_tokens, cache_write_tokens,
           cost_micro_cents::numeric / 1000000 AS cost_dollars,
           session_id, task_id, created_at
    FROM token_usage WHERE tenant_id = $1
    ORDER BY created_at DESC, id DESC LIMIT $2::integer
) q
