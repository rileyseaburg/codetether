WITH changed AS (
    UPDATE stripe_meter_outbox
    SET state='accepted', accepted_at=COALESCE(accepted_at,NOW())
    WHERE id::text=$1 AND tenant_id=$2
      AND state IN ('sending','reconcile','accepted') AND attempt_count>0
    RETURNING usage_id,tenant_id
), reported AS (
    UPDATE token_usage u
    SET stripe_reported=TRUE, stripe_reported_at=COALESCE(stripe_reported_at,NOW())
    FROM changed c WHERE u.id=c.usage_id AND u.tenant_id=c.tenant_id
    RETURNING u.id
)
SELECT jsonb_build_object('finished', EXISTS (SELECT 1 FROM reported))
