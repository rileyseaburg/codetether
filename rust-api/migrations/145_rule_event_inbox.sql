CREATE TABLE IF NOT EXISTS rule_event_inbox (
    source TEXT NOT NULL,
    event_id TEXT NOT NULL,
    tenant_id TEXT NOT NULL REFERENCES tenants(id) ON DELETE CASCADE,
    owner_id TEXT NOT NULL,
    workspace_id TEXT NOT NULL,
    event_type TEXT NOT NULL,
    event_data JSONB NOT NULL,
    rule_ids JSONB NOT NULL CHECK (jsonb_typeof(rule_ids) = 'array'),
    position INTEGER NOT NULL DEFAULT 0 CHECK (position >= 0),
    created_at TIMESTAMPTZ NOT NULL DEFAULT clock_timestamp(),
    updated_at TIMESTAMPTZ NOT NULL DEFAULT clock_timestamp(),
    PRIMARY KEY (source,event_id)
);
CREATE INDEX IF NOT EXISTS rule_event_inbox_tenant ON rule_event_inbox(tenant_id,workspace_id);
