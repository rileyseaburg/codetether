WITH registered AS (
    INSERT INTO workers (worker_id,tenant_id,name,capabilities,hostname,models,global_workspace_id,advertised_workspaces,registered_at,last_seen,status)
    VALUES ($1,$2,$3::jsonb->>'name',$3::jsonb->'capabilities',$3::jsonb->>'hostname',$3::jsonb->'models',$3::jsonb->>'global_workspace_id',$3::jsonb->'workspaces',$4::timestamptz,$4::timestamptz,'active')
    ON CONFLICT (worker_id) DO UPDATE SET name=EXCLUDED.name,capabilities=EXCLUDED.capabilities,
        hostname=EXCLUDED.hostname,models=EXCLUDED.models,global_workspace_id=EXCLUDED.global_workspace_id,
        advertised_workspaces=EXCLUDED.advertised_workspaces,last_seen=EXCLUDED.last_seen,status='active'
    WHERE workers.tenant_id=EXCLUDED.tenant_id
    RETURNING worker_id,name,capabilities,hostname,models,global_workspace_id,
              advertised_workspaces AS workspaces,registered_at,last_seen,status
) SELECT to_jsonb(registered) FROM registered
