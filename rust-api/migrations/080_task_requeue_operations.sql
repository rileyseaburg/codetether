CREATE TABLE task_requeue_operations (
 tenant_id TEXT NOT NULL,
 user_id TEXT NOT NULL,
 operation_key TEXT NOT NULL,
 task_id TEXT NOT NULL,
 response JSONB NOT NULL,
 created_at TIMESTAMPTZ NOT NULL DEFAULT NOW(),
 PRIMARY KEY(tenant_id,user_id,operation_key)
);
