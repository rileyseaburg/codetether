WITH candidates AS (
    SELECT CASE WHEN context->>'number' ~ '^[1-9][0-9]{0,18}$'
                THEN (context->>'number')::numeric END AS issue
    FROM forgejo_webhook_inbox
    WHERE context->>'repo'=$1 AND api_base=$2
      AND state IN ('pending','dispatched')
), pending AS (
    SELECT DISTINCT issue FROM candidates
    WHERE issue > $3::numeric AND issue <= 9223372036854775807
    ORDER BY issue LIMIT 9
)
SELECT jsonb_build_object('issue',issue::text) FROM pending ORDER BY issue
