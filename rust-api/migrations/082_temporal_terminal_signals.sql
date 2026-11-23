CREATE TABLE temporal_terminal_signals (
    tenant_id TEXT NOT NULL,
    task_id TEXT NOT NULL,
    gateway TEXT NOT NULL,
    namespace TEXT NOT NULL,
    remote_task_id BIGINT NOT NULL CHECK (remote_task_id > 0),
    run_id TEXT NOT NULL,
    request_id TEXT NOT NULL UNIQUE,
    payload JSONB NOT NULL,
    state TEXT NOT NULL CHECK (state IN ('pending','accepted')),
    created_at TIMESTAMPTZ NOT NULL DEFAULT NOW(),
    updated_at TIMESTAMPTZ NOT NULL DEFAULT NOW(),
    PRIMARY KEY (tenant_id, task_id)
);
