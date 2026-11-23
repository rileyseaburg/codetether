CREATE TABLE forgejo_owner_ci_retries (
    tenant_id TEXT NOT NULL,
    owner_task_id TEXT NOT NULL,
    signature TEXT NOT NULL,
    states JSONB NOT NULL,
    requested_epoch BIGINT NOT NULL CHECK(requested_epoch > 0),
    created_at TIMESTAMPTZ NOT NULL DEFAULT NOW(),
    PRIMARY KEY(tenant_id,owner_task_id,signature)
);
