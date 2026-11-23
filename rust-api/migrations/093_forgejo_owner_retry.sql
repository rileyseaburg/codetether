CREATE TABLE forgejo_owner_retries (
    tenant_id TEXT NOT NULL,
    owner_task_id TEXT NOT NULL,
    requested_epoch BIGINT NOT NULL CHECK(requested_epoch > 0),
    consumed_epoch BIGINT NOT NULL DEFAULT 0 CHECK(consumed_epoch >= 0),
    updated_at TIMESTAMPTZ NOT NULL DEFAULT NOW(),
    PRIMARY KEY(tenant_id,owner_task_id)
);
