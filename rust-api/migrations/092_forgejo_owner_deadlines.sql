CREATE TABLE forgejo_owner_deadlines (
    tenant_id TEXT NOT NULL,
    owner_task_id TEXT NOT NULL,
    attempt BIGINT NOT NULL CHECK(attempt > 0),
    started_at TIMESTAMPTZ NOT NULL,
    execution_started_at TIMESTAMPTZ,
    PRIMARY KEY(tenant_id,owner_task_id,attempt)
);
