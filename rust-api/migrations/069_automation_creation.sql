-- Durable replay scope is the verified tenant and user, never a global header key.
CREATE TABLE IF NOT EXISTS automation_creation_operations (
 tenant_id TEXT NOT NULL,
 user_id TEXT NOT NULL,
 operation_key TEXT NOT NULL,
 request JSONB NOT NULL,
 task_id TEXT NOT NULL UNIQUE,
 run_id TEXT NOT NULL UNIQUE,
 response JSONB,
 created_at TIMESTAMPTZ NOT NULL DEFAULT NOW(),
 PRIMARY KEY(tenant_id,user_id,operation_key)
);
