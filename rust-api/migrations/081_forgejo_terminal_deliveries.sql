CREATE TABLE forgejo_terminal_deliveries (
    tenant_id TEXT NOT NULL,
    task_id TEXT NOT NULL,
    repository TEXT NOT NULL,
    remote_task_id BIGINT NOT NULL CHECK (remote_task_id > 0),
    issue_number BIGINT NOT NULL CHECK (issue_number > 0),
    gateway TEXT NOT NULL,
    body TEXT NOT NULL,
    state TEXT NOT NULL CHECK (state IN ('posting','delivered')),
    comment_id BIGINT CHECK (comment_id > 0),
    created_at TIMESTAMPTZ NOT NULL DEFAULT NOW(),
    updated_at TIMESTAMPTZ NOT NULL DEFAULT NOW(),
    PRIMARY KEY (tenant_id, task_id),
    CHECK ((state = 'delivered') = (comment_id IS NOT NULL))
);
