-- Signed status receipts are intent, not authority to dispatch a remediation.
CREATE TABLE forgejo_status_inbox (
    tenant_id TEXT NOT NULL REFERENCES tenants(id),
    repository TEXT NOT NULL,
    payload_digest TEXT NOT NULL,
    workspace_id TEXT NOT NULL REFERENCES workspaces(id),
    worker TEXT NOT NULL,
    model TEXT NOT NULL,
    intent JSONB NOT NULL,
    state TEXT NOT NULL DEFAULT 'pending_resolution' CHECK (state = 'pending_resolution'),
    received_at TIMESTAMPTZ NOT NULL DEFAULT clock_timestamp(),
    PRIMARY KEY (tenant_id, repository, payload_digest)
);
CREATE INDEX forgejo_status_inbox_pending
    ON forgejo_status_inbox(tenant_id, repository, received_at, payload_digest);
