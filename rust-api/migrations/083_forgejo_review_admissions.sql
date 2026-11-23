CREATE TABLE forgejo_review_admissions (
    tenant_id TEXT NOT NULL,
    work_key TEXT NOT NULL,
    parent_task_id TEXT NOT NULL,
    task_id TEXT NOT NULL,
    run_id TEXT NOT NULL,
    request JSONB NOT NULL,
    created_at TIMESTAMPTZ NOT NULL DEFAULT NOW(),
    PRIMARY KEY (tenant_id, work_key),
    UNIQUE (task_id),
    UNIQUE (run_id)
);
