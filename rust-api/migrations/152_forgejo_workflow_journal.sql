CREATE TABLE forgejo_workflow_journal (
    tenant_id TEXT NOT NULL,
    repository TEXT NOT NULL,
    delivery_key TEXT NOT NULL,
    remote_task_id BIGINT NOT NULL CHECK (remote_task_id > 0),
    version INTEGER NOT NULL DEFAULT 1 CHECK (version = 1),
    is_pr BOOLEAN NOT NULL,
    revision BIGINT NOT NULL DEFAULT 0 CHECK (revision >= 0),
    PRIMARY KEY (tenant_id, repository, delivery_key),
    FOREIGN KEY (tenant_id, repository, delivery_key)
        REFERENCES forgejo_task_creation(tenant_id, repository, delivery_key)
);
CREATE TABLE forgejo_workflow_events (
    tenant_id TEXT NOT NULL,
    repository TEXT NOT NULL,
    delivery_key TEXT NOT NULL,
    revision BIGINT NOT NULL CHECK (revision > 0),
    event_id TEXT NOT NULL,
    payload JSONB NOT NULL,
    received_at TIMESTAMPTZ NOT NULL DEFAULT NOW(),
    PRIMARY KEY (tenant_id, repository, delivery_key, revision),
    UNIQUE (tenant_id, repository, delivery_key, event_id),
    FOREIGN KEY (tenant_id, repository, delivery_key)
        REFERENCES forgejo_workflow_journal(tenant_id, repository, delivery_key)
);
