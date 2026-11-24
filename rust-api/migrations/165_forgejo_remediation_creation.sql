CREATE TABLE forgejo_remediation_creation (
    tenant_id TEXT NOT NULL,
    repository TEXT NOT NULL,
    head_sha TEXT NOT NULL,
    gateway TEXT NOT NULL,
    idempotency_key TEXT NOT NULL,
    payload JSONB NOT NULL,
    remote_task_id BIGINT CHECK (remote_task_id > 0),
    html_url TEXT,
    created_at TIMESTAMPTZ NOT NULL DEFAULT NOW(),
    updated_at TIMESTAMPTZ NOT NULL DEFAULT NOW(),
    PRIMARY KEY (tenant_id, repository, head_sha),
    FOREIGN KEY (tenant_id, repository, head_sha)
        REFERENCES forgejo_remediation_inbox(tenant_id, repository, head_sha),
    UNIQUE (gateway, repository, idempotency_key),
    CHECK ((remote_task_id IS NULL) = (html_url IS NULL))
);
