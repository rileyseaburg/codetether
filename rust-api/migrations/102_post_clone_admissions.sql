-- Authoritative parent/child linkage for post-clone routing and reconciliation.
-- Do not infer this record from editable task metadata.
CREATE TABLE post_clone_admissions (
    tenant_id TEXT NOT NULL,
    parent_task_id TEXT NOT NULL,
    task_id TEXT NOT NULL,
    run_id TEXT NOT NULL,
    workspace_id TEXT NOT NULL,
    created_at TIMESTAMPTZ NOT NULL DEFAULT NOW(),
    PRIMARY KEY (tenant_id, parent_task_id),
    UNIQUE (task_id),
    UNIQUE (run_id),
    CHECK (parent_task_id <> task_id)
);
