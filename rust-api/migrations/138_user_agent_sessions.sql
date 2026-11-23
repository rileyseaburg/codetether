CREATE TABLE IF NOT EXISTS user_agent_sessions (
    session_id TEXT PRIMARY KEY DEFAULT gen_random_uuid()::text,
    tenant_id TEXT NOT NULL REFERENCES tenants(id) ON DELETE CASCADE,
    user_id TEXT NOT NULL REFERENCES users(id) ON DELETE CASCADE,
    workspace_id TEXT NOT NULL REFERENCES workspaces(id) ON DELETE CASCADE,
    agent_type TEXT NOT NULL,
    device_id TEXT,
    created_at TIMESTAMPTZ NOT NULL DEFAULT clock_timestamp(),
    last_activity TIMESTAMPTZ NOT NULL DEFAULT clock_timestamp()
);
CREATE INDEX IF NOT EXISTS user_agent_sessions_owner_idx ON user_agent_sessions(tenant_id,user_id);
COMMENT ON TABLE user_agent_sessions IS 'User session tracking metadata; execution and conversation state remains in the native worker/conversation protocols';
