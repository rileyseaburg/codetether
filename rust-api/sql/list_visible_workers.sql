SELECT to_jsonb(worker_view)
FROM (
    SELECT worker_id, name, capabilities, hostname, models,
           global_workspace_id, registered_at, last_seen, status
    FROM workers
    WHERE tenant_id = $1
      AND ($2::text IS NULL OR worker_id = $2)
      AND (
          $2::text IS NOT NULL
          OR $4::jsonb ? worker_id
          OR (
              (NOT $5::boolean OR last_seen > $3::timestamptz - INTERVAL '5 minutes')
              AND ($6::bigint = 0 OR EXTRACT(EPOCH FROM ($3::timestamptz - last_seen)) < $6::bigint * 3600)
          )
      )
    ORDER BY worker_id
    LIMIT 4097
) AS worker_view
