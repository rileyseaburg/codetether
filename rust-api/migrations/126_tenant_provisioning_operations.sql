-- One initial provisioning attempt per user. Secret values never enter this log.
CREATE TABLE tenant_provisioning_operations (
 user_id TEXT PRIMARY KEY REFERENCES users(id),
 tenant_id TEXT NOT NULL UNIQUE,
 realm_name TEXT NOT NULL UNIQUE,
 operation_key TEXT NOT NULL,
 intent JSONB NOT NULL,
 phase TEXT NOT NULL CHECK (phase IN ('ready','realm_started','realm_confirmed','completed','rejected')),
 outcome TEXT,
 created_at TIMESTAMPTZ NOT NULL DEFAULT clock_timestamp(),
 updated_at TIMESTAMPTZ NOT NULL DEFAULT clock_timestamp()
);
