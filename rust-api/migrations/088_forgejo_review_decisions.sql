CREATE TABLE forgejo_review_decisions (
    tenant_id TEXT NOT NULL,
    owner_task_id TEXT NOT NULL,
    attempt BIGINT NOT NULL CHECK (attempt > 0),
    repository TEXT NOT NULL,
    pr_number BIGINT NOT NULL CHECK (pr_number > 0),
    head_sha TEXT NOT NULL,
    decision JSONB NOT NULL,
    state TEXT NOT NULL DEFAULT 'pending' CHECK (state IN ('pending','published','cancelled')),
    created_at TIMESTAMPTZ NOT NULL DEFAULT NOW(),
    PRIMARY KEY (tenant_id,owner_task_id,attempt)
);
