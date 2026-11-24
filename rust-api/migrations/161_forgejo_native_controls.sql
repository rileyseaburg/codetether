CREATE TABLE forgejo_native_controls (
    tenant_id TEXT NOT NULL,
    request_id TEXT NOT NULL,
    repository TEXT NOT NULL,
    delivery_key TEXT NOT NULL,
    digest TEXT NOT NULL,
    event_id TEXT NOT NULL,
    created_at TIMESTAMPTZ NOT NULL DEFAULT NOW(),
    PRIMARY KEY (tenant_id, request_id),
    FOREIGN KEY (tenant_id, repository, delivery_key, event_id)
        REFERENCES forgejo_workflow_events(tenant_id, repository, delivery_key, event_id)
);
