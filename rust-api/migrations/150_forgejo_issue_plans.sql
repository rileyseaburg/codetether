CREATE TABLE forgejo_issue_plans (
    tenant_id TEXT NOT NULL,
    repository TEXT NOT NULL,
    delivery_key TEXT NOT NULL,
    gateway TEXT NOT NULL,
    plan JSONB NOT NULL,
    created_at TIMESTAMPTZ NOT NULL DEFAULT NOW(),
    PRIMARY KEY (tenant_id, repository, delivery_key),
    FOREIGN KEY (tenant_id, repository, delivery_key)
        REFERENCES forgejo_issue_inbox(tenant_id, repository, delivery_key)
);
