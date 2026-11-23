-- Retain cleanup evidence even when a session or workspace is later removed.
CREATE TABLE IF NOT EXISTS knative_cleanup_operations (
 tenant_id TEXT NOT NULL,
 workspace_id TEXT NOT NULL,
 session_id TEXT NOT NULL,
 operation_key TEXT NOT NULL,
 namespace TEXT NOT NULL,
 service_uid TEXT NOT NULL CHECK (service_uid <> ''),
 trigger_uid TEXT NOT NULL CHECK (trigger_uid <> ''),
 phase TEXT NOT NULL DEFAULT 'admitted' CHECK (phase IN ('admitted','trigger_deleting','trigger_absent','service_deleting','completed')),
 uncertain BOOLEAN NOT NULL DEFAULT FALSE,
 created_at TIMESTAMPTZ NOT NULL DEFAULT NOW(),
 updated_at TIMESTAMPTZ NOT NULL DEFAULT NOW(),
 PRIMARY KEY (tenant_id,workspace_id,session_id,operation_key)
);
CREATE UNIQUE INDEX IF NOT EXISTS knative_cleanup_active_session
 ON knative_cleanup_operations(tenant_id,workspace_id,session_id)
 WHERE phase <> 'completed';
