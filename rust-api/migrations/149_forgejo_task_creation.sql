CREATE TABLE forgejo_task_creation (
    tenant_id TEXT NOT NULL,
    repository TEXT NOT NULL,
    delivery_key TEXT NOT NULL,
    gateway TEXT NOT NULL,
    idempotency_key TEXT NOT NULL,
    payload JSONB NOT NULL,
    remote_task_id BIGINT CHECK (remote_task_id > 0),
    html_url TEXT,
    created_at TIMESTAMPTZ NOT NULL DEFAULT NOW(),
    updated_at TIMESTAMPTZ NOT NULL DEFAULT NOW(),
    PRIMARY KEY (tenant_id, repository, delivery_key),
    FOREIGN KEY (tenant_id, repository, delivery_key)
        REFERENCES forgejo_issue_inbox(tenant_id, repository, delivery_key),
    UNIQUE (gateway, repository, idempotency_key),
    CHECK ((remote_task_id IS NULL) = (html_url IS NULL))
);
