CREATE TABLE forgejo_remediation_inbox (
    tenant_id TEXT NOT NULL,
    repository TEXT NOT NULL,
    head_sha TEXT NOT NULL,
    pull_request_number BIGINT NOT NULL CHECK (pull_request_number > 0),
    workspace_id TEXT NOT NULL,
    worker TEXT NOT NULL,
    model TEXT NOT NULL,
    request JSONB NOT NULL,
    state TEXT NOT NULL DEFAULT 'pending_verification' CHECK (state = 'pending_verification'),
    received_at TIMESTAMPTZ NOT NULL DEFAULT NOW(),
    PRIMARY KEY (tenant_id, repository, head_sha)
);
