CREATE TABLE forgejo_finalization_status (
    tenant_id TEXT NOT NULL,
    repository TEXT NOT NULL,
    delivery_key TEXT NOT NULL,
    attempt BIGINT NOT NULL CHECK (attempt > 0),
    gateway TEXT NOT NULL,
    remote_task_id BIGINT NOT NULL CHECK (remote_task_id > 0),
    active_task_id TEXT NOT NULL,
    status TEXT NOT NULL CHECK (status IN ('completed','failed','cancelled')),
    started_at TIMESTAMPTZ NOT NULL DEFAULT NOW(),
    confirmed_at TIMESTAMPTZ,
    PRIMARY KEY (tenant_id,repository,delivery_key,attempt),
    FOREIGN KEY (tenant_id,repository,delivery_key)
        REFERENCES forgejo_workflow_journal(tenant_id,repository,delivery_key)
);
