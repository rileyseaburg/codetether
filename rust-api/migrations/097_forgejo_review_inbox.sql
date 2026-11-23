-- Incoming signed events carry no authority to choose tenant, workspace or model.
CREATE TABLE forgejo_review_enrollments (
    tenant_id TEXT NOT NULL,
    repository TEXT NOT NULL,
    pr_number BIGINT NOT NULL CHECK (pr_number > 0),
    workspace_id TEXT NOT NULL,
    worker TEXT NOT NULL,
    model TEXT NOT NULL,
    updated_at TIMESTAMPTZ NOT NULL DEFAULT NOW(),
    PRIMARY KEY (tenant_id, repository, pr_number)
);
CREATE TABLE forgejo_review_inbox (
    tenant_id TEXT NOT NULL,
    repository TEXT NOT NULL,
    payload_digest TEXT NOT NULL CHECK (length(payload_digest) = 64),
    pr_number BIGINT NOT NULL CHECK (pr_number > 0),
    action TEXT NOT NULL CHECK (action IN ('reconcile', 'retry', 'close')),
    created_at TIMESTAMPTZ NOT NULL DEFAULT NOW(),
    consumed_at TIMESTAMPTZ,
    PRIMARY KEY (tenant_id, repository, payload_digest),
    FOREIGN KEY (tenant_id, repository, pr_number)
        REFERENCES forgejo_review_enrollments (tenant_id, repository, pr_number)
);
CREATE INDEX forgejo_review_inbox_pending ON forgejo_review_inbox (created_at)
    WHERE consumed_at IS NULL;
