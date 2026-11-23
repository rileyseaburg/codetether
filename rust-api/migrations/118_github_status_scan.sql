-- Fair bounded discovery; scanning never grants permission to publish.
CREATE TABLE github_status_scan (
    tenant_id TEXT NOT NULL,
    installation_id BIGINT NOT NULL CHECK (installation_id > 0),
    repository TEXT NOT NULL,
    operation TEXT NOT NULL,
    checked_at TIMESTAMPTZ NOT NULL DEFAULT clock_timestamp(),
    PRIMARY KEY (tenant_id, installation_id, repository, operation)
);
