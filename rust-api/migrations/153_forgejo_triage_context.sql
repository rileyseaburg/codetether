CREATE TABLE forgejo_triage_context (
    tenant_id TEXT NOT NULL,
    repository TEXT NOT NULL,
    delivery_key TEXT NOT NULL,
    gateway TEXT NOT NULL,
    prefix TEXT NOT NULL,
    available BOOLEAN NOT NULL,
    created_at TIMESTAMPTZ NOT NULL DEFAULT NOW(),
    PRIMARY KEY (tenant_id, repository, delivery_key),
    FOREIGN KEY (tenant_id, repository, delivery_key)
        REFERENCES forgejo_task_creation(tenant_id, repository, delivery_key)
);
