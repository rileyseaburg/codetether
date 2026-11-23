WITH candidates AS (
    SELECT c.id,c.created_at,
      (NOT COALESCE(c.funnel_forwarded,FALSE)
       AND c.event_type IN ('signup','signup_complete','subscription','subscription_start','cta_click')
       AND (COALESCE(c.session_id,'')<>'' OR c.variant_ids<>'{}'::jsonb)
       AND NOT EXISTS (SELECT 1 FROM conversion_deliveries d WHERE d.conversion_id=c.id AND d.target='funnel')) AS funnel,
      (NOT COALESCE(c.google_forwarded,FALSE)
       AND c.event_type IN ('signup','trial_start','subscription') AND COALESCE(c.email,'')<>''
       AND NOT EXISTS (SELECT 1 FROM conversion_deliveries d WHERE d.conversion_id=c.id AND d.target='google')) AS google
    FROM conversion_events c
    WHERE c.created_at >= $1::timestamptz - interval '7 days'
      AND c.created_at <= $1::timestamptz
)
SELECT jsonb_build_object('id',id,'funnel',funnel,'google',google)
FROM candidates WHERE funnel OR google ORDER BY created_at,id LIMIT 50
