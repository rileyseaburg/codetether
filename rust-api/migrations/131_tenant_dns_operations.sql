CREATE TABLE tenant_dns_operations (
 tenant_id TEXT PRIMARY KEY REFERENCES tenants(id),
 tunnel_key TEXT NOT NULL,
 intent JSONB NOT NULL,
 phase TEXT NOT NULL CHECK(phase IN ('started','confirmed')),
 dns_record_id TEXT,
 updated_at TIMESTAMPTZ NOT NULL DEFAULT clock_timestamp()
);
CREATE INDEX tenant_dns_unresolved_tunnel ON tenant_dns_operations(tunnel_key) WHERE phase='started';
