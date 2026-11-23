CREATE TABLE github_fix_admissions (
    tenant_id TEXT NOT NULL,
    review_task_id TEXT NOT NULL,
    review_run_id TEXT NOT NULL,
    task_id TEXT NOT NULL UNIQUE,
    run_id TEXT NOT NULL UNIQUE,
    workspace_id TEXT NOT NULL,
    installation_id BIGINT NOT NULL CHECK (installation_id > 0),
    repository TEXT NOT NULL,
    pr_number BIGINT NOT NULL CHECK (pr_number > 0),
    head_sha TEXT NOT NULL CHECK (head_sha ~ '^[0-9a-f]{40}$'),
    attempt INTEGER NOT NULL CHECK (attempt BETWEEN 1 AND 5),
    metadata JSONB NOT NULL CHECK (jsonb_typeof(metadata)='object'),
    created_at TIMESTAMPTZ NOT NULL DEFAULT NOW(),
    PRIMARY KEY (tenant_id,review_task_id),
    UNIQUE (tenant_id,installation_id,repository,pr_number,head_sha,attempt)
);
