CREATE TABLE IF NOT EXISTS user_workspace_associations (
    tenant_id TEXT NOT NULL REFERENCES tenants(id) ON DELETE CASCADE,
    user_id TEXT NOT NULL REFERENCES users(id) ON DELETE CASCADE,
    workspace_id TEXT NOT NULL REFERENCES workspaces(id) ON DELETE CASCADE,
    role TEXT NOT NULL CHECK (role IN ('owner','collaborator','viewer')),
    created_at TIMESTAMPTZ NOT NULL DEFAULT clock_timestamp(),
    last_accessed TIMESTAMPTZ NOT NULL DEFAULT clock_timestamp(),
    PRIMARY KEY (tenant_id,user_id,workspace_id)
);
COMMENT ON COLUMN user_workspace_associations.role IS
    'Association display metadata only; workspace authority is always resolved through current OPA policy and tenant ownership';
