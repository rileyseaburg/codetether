CREATE TABLE forgejo_issue_pr_publications (
    tenant_id TEXT NOT NULL,
    repository TEXT NOT NULL,
    issue_number BIGINT NOT NULL CHECK (issue_number > 0),
    delivery_key TEXT NOT NULL,
    parent_task_id TEXT NOT NULL,
    gateway TEXT NOT NULL,
    prepared JSONB NOT NULL,
    pr_number BIGINT CHECK (pr_number > 0),
    created_at TIMESTAMPTZ NOT NULL DEFAULT NOW(),
    confirmed_at TIMESTAMPTZ,
    PRIMARY KEY (tenant_id, repository, issue_number),
    FOREIGN KEY (tenant_id,repository,delivery_key)
        REFERENCES forgejo_workflow_journal(tenant_id,repository,delivery_key)
);
