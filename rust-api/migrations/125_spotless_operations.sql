-- One tenant/subject-scoped mutation key owns at most one execution attempt.
CREATE TABLE spotless_operations (
 tenant_id TEXT NOT NULL,
 user_id TEXT NOT NULL,
 operation_key TEXT NOT NULL,
 account_id TEXT NOT NULL,
 tool_name TEXT NOT NULL,
 request JSONB NOT NULL,
 attempt_id UUID NOT NULL,
 phase TEXT NOT NULL CHECK (phase IN ('initial_started','activation_ready','activation_started','completed')),
 initial_outcome JSONB,
 activation_request JSONB,
 activation_outcome JSONB,
 created_at TIMESTAMPTZ NOT NULL DEFAULT clock_timestamp(),
 updated_at TIMESTAMPTZ NOT NULL DEFAULT clock_timestamp(),
 PRIMARY KEY(tenant_id,user_id,operation_key)
);
