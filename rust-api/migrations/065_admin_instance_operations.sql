CREATE TABLE IF NOT EXISTS admin_instance_operations (
 id TEXT PRIMARY KEY,
 actor_id TEXT NOT NULL,
 tenant_id TEXT NOT NULL REFERENCES tenants(id),
 namespace TEXT NOT NULL,
 request JSONB NOT NULL,
 status TEXT NOT NULL CHECK(status IN ('running','completed','unknown','rejected')),
 result JSONB,
 created_at TIMESTAMPTZ NOT NULL DEFAULT NOW(),
 updated_at TIMESTAMPTZ NOT NULL DEFAULT NOW()
);
CREATE UNIQUE INDEX IF NOT EXISTS admin_instance_operation_unresolved
 ON admin_instance_operations(namespace) WHERE status IN ('running','unknown');
