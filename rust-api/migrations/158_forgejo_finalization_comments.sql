CREATE TABLE forgejo_finalization_comments (
    tenant_id TEXT NOT NULL,
    repository TEXT NOT NULL,
    delivery_key TEXT NOT NULL,
    attempt BIGINT NOT NULL,
    issue_number BIGINT NOT NULL CHECK (issue_number > 0),
    body TEXT NOT NULL,
    comment_id BIGINT CHECK (comment_id > 0),
    started_at TIMESTAMPTZ NOT NULL DEFAULT NOW(),
    confirmed_at TIMESTAMPTZ,
    PRIMARY KEY (tenant_id,repository,delivery_key,attempt),
    FOREIGN KEY (tenant_id,repository,delivery_key,attempt)
        REFERENCES forgejo_finalization_status(tenant_id,repository,delivery_key,attempt),
    CHECK ((comment_id IS NULL) = (confirmed_at IS NULL))
);
