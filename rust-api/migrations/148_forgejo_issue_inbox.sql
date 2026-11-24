-- Native intake is isolated from the legacy Python dispatcher until cutover.
CREATE TABLE forgejo_issue_inbox (
    tenant_id TEXT NOT NULL,
    repository TEXT NOT NULL,
    delivery_key TEXT NOT NULL,
    event_name TEXT NOT NULL,
    payload_digest TEXT NOT NULL,
    workspace_id TEXT NOT NULL,
    worker TEXT NOT NULL,
    model TEXT NOT NULL,
    context JSONB NOT NULL,
    received_at TIMESTAMPTZ NOT NULL DEFAULT NOW(),
    PRIMARY KEY (tenant_id, repository, delivery_key)
);
