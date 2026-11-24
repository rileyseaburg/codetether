-- Ownership handoff preserves the old receipt and records its native successor.
CREATE TABLE forgejo_legacy_transfers (
    delivery_id TEXT PRIMARY KEY REFERENCES forgejo_webhook_inbox(delivery_id),
    tenant_id TEXT NOT NULL REFERENCES tenants(id),
    repository TEXT NOT NULL,
    delivery_key TEXT NOT NULL,
    workspace_id TEXT NOT NULL REFERENCES workspaces(id),
    worker TEXT NOT NULL,
    model TEXT NOT NULL,
    source_digest TEXT NOT NULL,
    transferred_at TIMESTAMPTZ NOT NULL DEFAULT clock_timestamp(),
    FOREIGN KEY (tenant_id, repository, delivery_key)
        REFERENCES forgejo_issue_inbox(tenant_id, repository, delivery_key)
);
