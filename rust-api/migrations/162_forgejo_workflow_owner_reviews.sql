CREATE TABLE forgejo_workflow_owner_reviews (
    tenant_id TEXT NOT NULL,
    repository TEXT NOT NULL,
    delivery_key TEXT NOT NULL,
    parent_task_id TEXT NOT NULL,
    owner_task_id TEXT NOT NULL REFERENCES tasks(id),
    owner_workspace_id TEXT NOT NULL,
    owner_attempt BIGINT NOT NULL CHECK (owner_attempt > 0),
    created_at TIMESTAMPTZ NOT NULL DEFAULT NOW(),
    PRIMARY KEY (tenant_id, repository, delivery_key, parent_task_id),
    FOREIGN KEY (tenant_id, repository, delivery_key, parent_task_id)
        REFERENCES forgejo_workflow_review_targets(tenant_id, repository, delivery_key, parent_task_id)
);
