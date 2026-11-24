-- A cancellation request is not evidence that a worker has stopped.
CREATE TABLE execution_cancellation_requests (
    id TEXT PRIMARY KEY,
    tenant_id TEXT NOT NULL REFERENCES tenants(id),
    task_id TEXT NOT NULL REFERENCES tasks(id),
    run_id TEXT NOT NULL REFERENCES task_runs(id),
    worker_id TEXT NOT NULL,
    resume_attempt INTEGER NOT NULL CHECK (resume_attempt >= 0),
    requested_at TIMESTAMPTZ NOT NULL DEFAULT clock_timestamp(),
    acknowledged_at TIMESTAMPTZ,
    UNIQUE (tenant_id, run_id, resume_attempt)
);
CREATE INDEX execution_cancellation_requests_pending
    ON execution_cancellation_requests(tenant_id, task_id)
    WHERE acknowledged_at IS NULL;
