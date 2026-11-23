CREATE TABLE IF NOT EXISTS interactive_session_operations (
 id TEXT PRIMARY KEY,
 tenant_id TEXT NOT NULL,
 workspace_id TEXT NOT NULL,
 session_id TEXT NOT NULL,
 status TEXT NOT NULL DEFAULT 'active' CHECK (status IN ('active','completed','uncertain')),
 created_at TIMESTAMPTZ NOT NULL DEFAULT NOW(),
 updated_at TIMESTAMPTZ NOT NULL DEFAULT NOW()
);
CREATE INDEX IF NOT EXISTS interactive_session_pending
 ON interactive_session_operations(tenant_id,workspace_id) WHERE status<>'completed';
