-- Run AFTER lock_usage_owner.sql, as a separate command on the same connection.
-- $1 tenant, $2 session, $3 message. Two rows expose legacy duplicates.
SELECT u.id AS usage_id, u.tenant_id, u.session_id, u.message_id,
       u.provider, u.model, u.input_tokens, u.output_tokens,
       COALESCE(u.reasoning_tokens, 0) AS reasoning_tokens,
       COALESCE(u.cache_read_tokens, 0) AS cache_read_tokens,
       COALESCE(u.cache_write_tokens, 0) AS cache_write_tokens,
       u.cost_micro_cents, COALESCE(t.token_balance_micro_cents, 0) AS remaining_balance_micro_cents,
       (t.monthly_spend_limit_cents IS NOT NULL AND
        (SELECT COALESCE(SUM(cost_micro_cents), 0) FROM token_usage
         WHERE tenant_id = $1 AND created_at >= date_trunc('month', NOW()))
         > t.monthly_spend_limit_cents::BIGINT * 10000) AS over_limit
FROM token_usage u JOIN tenants t ON t.id = u.tenant_id
WHERE u.tenant_id = $1 AND u.session_id = $2 AND u.message_id = $3
ORDER BY u.id
LIMIT 2
