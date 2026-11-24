CREATE TABLE forgejo_workflow_review_targets (
    tenant_id TEXT NOT NULL,
    repository TEXT NOT NULL,
    delivery_key TEXT NOT NULL,
    parent_task_id TEXT NOT NULL,
    gateway TEXT NOT NULL,
    snapshot JSONB NOT NULL,
    created_at TIMESTAMPTZ NOT NULL DEFAULT NOW(),
    PRIMARY KEY (tenant_id,repository,delivery_key,parent_task_id),
    FOREIGN KEY (tenant_id,repository,delivery_key)
        REFERENCES forgejo_workflow_journal(tenant_id,repository,delivery_key)
);
