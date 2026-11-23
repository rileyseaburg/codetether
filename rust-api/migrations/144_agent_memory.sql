CREATE TABLE IF NOT EXISTS agent_memory_entries (
    tenant_id TEXT NOT NULL REFERENCES tenants(id),
    key TEXT NOT NULL CHECK (octet_length(key) BETWEEN 1 AND 256),
    value TEXT NOT NULL CHECK (octet_length(value) BETWEEN 1 AND 8192),
    position BIGSERIAL NOT NULL,
    updated_at TIMESTAMPTZ NOT NULL DEFAULT clock_timestamp(),
    PRIMARY KEY (tenant_id, key)
);
CREATE INDEX IF NOT EXISTS idx_agent_memory_order ON agent_memory_entries(tenant_id, position);
