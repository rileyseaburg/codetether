-- The task lock serializes cursor assignment and transcript projection.
SELECT jsonb_build_object(
    'id',id,'tenant_id',tenant_id,'worker_id',worker_id,'status',status,
    'workspace_id',workspace_id,'title',title,'metadata',metadata,
    'session_id',to_jsonb(tasks)->'session_id'
) FROM tasks WHERE id=$1 AND tenant_id=$2 FOR UPDATE
