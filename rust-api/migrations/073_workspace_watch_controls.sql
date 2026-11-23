CREATE TABLE workspace_watch_controls (
 workspace_id TEXT PRIMARY KEY REFERENCES workspaces(id) ON DELETE CASCADE,
 tenant_id TEXT NOT NULL REFERENCES tenants(id),
 enabled BOOLEAN NOT NULL,
 interval_seconds INTEGER NOT NULL DEFAULT 5 CHECK (interval_seconds BETWEEN 1 AND 3600),
 updated_by TEXT NOT NULL,
 updated_at TIMESTAMPTZ NOT NULL DEFAULT NOW()
);
