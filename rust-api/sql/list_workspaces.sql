SELECT to_jsonb(workspace_view) FROM (
    SELECT w.id, w.name, w.path, w.description, w.worker_id,
           COALESCE(w.agent_config, '{}'::jsonb) AS agent_config,
           w.created_at, w.updated_at, w.status, w.session_id, w.agent_port,
           w.minio_path, w.last_sync_at, w.git_url, w.git_branch
    FROM workspaces w
    LEFT JOIN workers worker ON worker.worker_id = w.worker_id AND worker.tenant_id = w.tenant_id
    WHERE w.tenant_id = $1
    ORDER BY COALESCE(worker.status = 'active' AND
             worker.last_seen >= $2::timestamptz - INTERVAL '300 seconds', false) DESC,
             (w.worker_id IS NOT NULL AND w.worker_id <> '') DESC,
             w.updated_at DESC NULLS LAST, w.created_at DESC NULLS LAST, w.id DESC
    LIMIT 4097
) AS workspace_view
