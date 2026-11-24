-- A signed control is pinned to one tenant, task and workflow execution.
-- Temporal receives a server-generated globally unique ID, not a tenant-local ID.
CREATE TABLE forgejo_control_requests (
    tenant_id TEXT NOT NULL,
    request_id TEXT NOT NULL,
    task_id TEXT NOT NULL,
    intent JSONB NOT NULL,
    temporal_request_id TEXT NOT NULL UNIQUE,
    state TEXT NOT NULL DEFAULT 'pending' CHECK (state IN ('pending','accepted')),
    created_at TIMESTAMPTZ NOT NULL DEFAULT NOW(),
    updated_at TIMESTAMPTZ NOT NULL DEFAULT NOW(),
    PRIMARY KEY (tenant_id, request_id)
);
