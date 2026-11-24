CREATE TABLE forgejo_status_admissions (
    tenant_id TEXT NOT NULL REFERENCES tenants(id),
    repository TEXT NOT NULL,
    pull_request_number BIGINT NOT NULL CHECK (pull_request_number > 0),
    head_sha TEXT NOT NULL,
    status_context TEXT NOT NULL,
    payload_digest TEXT NOT NULL,
    workspace_id TEXT NOT NULL REFERENCES workspaces(id),
    worker TEXT NOT NULL,
    model TEXT NOT NULL,
    clone_url TEXT NOT NULL,
    branch TEXT NOT NULL,
    task_id TEXT NOT NULL REFERENCES tasks(id),
    run_id TEXT NOT NULL REFERENCES task_runs(id),
    admitted_at TIMESTAMPTZ NOT NULL DEFAULT clock_timestamp(),
    PRIMARY KEY (tenant_id, repository, pull_request_number, head_sha, status_context),
    FOREIGN KEY (tenant_id, repository, payload_digest)
        REFERENCES forgejo_status_resolution(tenant_id, repository, payload_digest)
);
