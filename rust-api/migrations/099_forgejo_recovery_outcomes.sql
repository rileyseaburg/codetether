CREATE TABLE forgejo_recovery_outcomes (
    tenant_id TEXT NOT NULL,
    task_id TEXT NOT NULL,
    owner_task_id TEXT NOT NULL,
    attempt BIGINT NOT NULL CHECK (attempt > 0),
    outcome JSONB NOT NULL,
    created_at TIMESTAMPTZ NOT NULL DEFAULT NOW(),
    PRIMARY KEY (tenant_id, task_id)
);
