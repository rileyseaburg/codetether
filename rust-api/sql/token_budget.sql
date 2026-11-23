SELECT jsonb_build_object(
    'allowed', allowed, 'reason', reason,
    'balance_dollars', balance_micro_cents::numeric/1000000,
    'monthly_spend_dollars', monthly_spend_micro_cents::numeric/1000000,
    'monthly_limit_dollars', monthly_limit_cents::numeric/100,
    'billing_model', billing_model
) FROM check_token_budget($1,10000)
