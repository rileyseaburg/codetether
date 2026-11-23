CREATE TABLE IF NOT EXISTS admin_role_operations (
 id TEXT PRIMARY KEY,
 actor_id TEXT NOT NULL,
 realm_name TEXT NOT NULL,
 user_id TEXT NOT NULL,
 request JSONB NOT NULL,
 status TEXT NOT NULL CHECK(status IN ('running','completed','unknown')),
 result JSONB,
 created_at TIMESTAMPTZ NOT NULL DEFAULT NOW(),
 updated_at TIMESTAMPTZ NOT NULL DEFAULT NOW()
);
CREATE UNIQUE INDEX IF NOT EXISTS admin_role_operation_unresolved
 ON admin_role_operations(realm_name,user_id) WHERE status IN ('running','unknown');
