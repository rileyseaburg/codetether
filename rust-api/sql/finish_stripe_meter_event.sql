WITH changed AS (
    UPDATE stripe_meter_outbox
    SET state=$3, accepted_at=CASE WHEN $3='accepted' THEN NOW() ELSE NULL END
    WHERE id=$1::uuid AND tenant_id=$2 AND state='sending'
    RETURNING usage_id,tenant_id,state
), reported AS (
    UPDATE token_usage u SET stripe_reported=TRUE, stripe_reported_at=NOW()
    FROM changed c
    WHERE c.state='accepted' AND u.id=c.usage_id AND u.tenant_id=c.tenant_id
    RETURNING u.id
)
SELECT jsonb_build_object('finished',
    EXISTS (SELECT 1 FROM changed)
    AND ($3<>'accepted' OR EXISTS (SELECT 1 FROM reported)))
