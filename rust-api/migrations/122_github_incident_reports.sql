-- Stabilize accepted incident content and its reporting time across retries.
CREATE TABLE github_incident_reports (
    tenant_id TEXT NOT NULL,
    installation_id BIGINT NOT NULL CHECK (installation_id > 0),
    repository TEXT NOT NULL,
    request_id TEXT NOT NULL,
    workspace_id TEXT NOT NULL,
    worker TEXT NOT NULL,
    model TEXT NOT NULL,
    report_id TEXT NOT NULL UNIQUE,
    request JSONB NOT NULL CHECK (jsonb_typeof(request) = 'object'),
    reported_at TIMESTAMPTZ NOT NULL DEFAULT clock_timestamp(),
    PRIMARY KEY (tenant_id, installation_id, repository, request_id)
);
