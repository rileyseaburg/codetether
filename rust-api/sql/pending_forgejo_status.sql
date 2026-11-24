SELECT jsonb_build_object('digest',i.payload_digest)
FROM forgejo_status_inbox i
LEFT JOIN forgejo_status_resolution r USING(tenant_id,repository,payload_digest)
WHERE i.tenant_id=$1 AND i.repository=$2 AND i.workspace_id=$3 AND i.worker=$4 AND i.model=$5
  AND ($6::text IS NULL OR i.payload_digest>$6)
  AND NOT EXISTS (
    SELECT 1 FROM forgejo_status_admissions a
    WHERE a.tenant_id=i.tenant_id AND a.repository=i.repository
      AND a.pull_request_number=r.pull_request_number AND a.head_sha=r.head_sha
      AND a.status_context=i.intent->>'context'
      AND a.workspace_id=i.workspace_id AND a.worker=i.worker AND a.model=i.model
  )
ORDER BY i.payload_digest
LIMIT 33
