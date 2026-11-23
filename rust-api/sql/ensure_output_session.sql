-- Called only after locking the task and verifying its workspace's tenant.
WITH inserted AS (
    INSERT INTO sessions(id,workspace_id,tenant_id,title,last_activity_at,updated_at)
    VALUES ($1,$2,$3,$4,$5::timestamptz,$5::timestamptz)
    ON CONFLICT (id) DO UPDATE SET
        last_activity_at=GREATEST(sessions.last_activity_at,EXCLUDED.last_activity_at),
        updated_at=GREATEST(sessions.updated_at,EXCLUDED.updated_at),
        tenant_id=EXCLUDED.tenant_id
    WHERE sessions.workspace_id IS NOT DISTINCT FROM EXCLUDED.workspace_id
      AND (sessions.tenant_id=EXCLUDED.tenant_id
           OR (sessions.tenant_id IS NULL AND EXCLUDED.workspace_id IS NOT NULL))
    RETURNING id
) SELECT jsonb_build_object('id',id) FROM inserted
