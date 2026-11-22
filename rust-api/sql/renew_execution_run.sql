WITH renewed AS (
    UPDATE task_runs SET
        lease_expires_at=GREATEST(lease_expires_at, $5::timestamptz+make_interval(secs=>$6::integer)),
        last_heartbeat_at=GREATEST(last_heartbeat_at, $5::timestamptz),
        updated_at=GREATEST(updated_at, $5::timestamptz),
        checkpoint_seq=COALESCE($7::integer, checkpoint_seq),
        checkpoint=CASE WHEN $7::integer IS NULL THEN checkpoint ELSE $8::jsonb END,
        checkpoint_at=CASE WHEN $7::integer IS NULL THEN checkpoint_at ELSE $5::timestamptz END
    WHERE id=$1 AND task_id=$2 AND tenant_id=$3 AND lease_owner=$4
        AND status='running' AND lease_expires_at > $5::timestamptz
        AND ($7::integer IS NULL OR $7::integer > COALESCE(checkpoint_seq, 0))
    RETURNING id AS run_id, task_id, tenant_id, lease_owner, lease_expires_at, last_heartbeat_at,
        COALESCE(checkpoint_seq, 0) AS checkpoint_seq, checkpoint_at
) SELECT to_jsonb(renewed) FROM renewed
