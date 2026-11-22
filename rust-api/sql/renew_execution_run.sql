WITH renewed AS (
    UPDATE task_runs SET
        lease_expires_at=GREATEST(lease_expires_at, $5::timestamptz+make_interval(secs=>$6::integer)),
        last_heartbeat_at=GREATEST(last_heartbeat_at, $5::timestamptz),
        updated_at=GREATEST(updated_at, $5::timestamptz)
    WHERE id=$1 AND task_id=$2 AND tenant_id=$3 AND lease_owner=$4
        AND status='running' AND lease_expires_at > $5::timestamptz
    RETURNING id AS run_id, task_id, tenant_id, lease_owner, lease_expires_at, last_heartbeat_at
) SELECT to_jsonb(renewed) FROM renewed
