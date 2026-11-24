CREATE TABLE forgejo_triage_closures (
    tenant_id TEXT NOT NULL,
    repository TEXT NOT NULL,
    delivery_key TEXT NOT NULL,
    attempt BIGINT NOT NULL,
    started_at TIMESTAMPTZ NOT NULL DEFAULT NOW(),
    confirmed_at TIMESTAMPTZ,
    PRIMARY KEY (tenant_id, repository, delivery_key, attempt),
    FOREIGN KEY (tenant_id, repository, delivery_key, attempt)
        REFERENCES forgejo_triage_comments(tenant_id, repository, delivery_key, attempt)
);
