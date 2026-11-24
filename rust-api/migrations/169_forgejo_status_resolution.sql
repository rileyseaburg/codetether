-- A resolved target remains a snapshot; dispatch must recheck the live PR.
CREATE TABLE forgejo_status_resolution (
    tenant_id TEXT NOT NULL,
    repository TEXT NOT NULL,
    payload_digest TEXT NOT NULL,
    pull_request_number BIGINT NOT NULL CHECK (pull_request_number > 0),
    head_sha TEXT NOT NULL,
    branch TEXT NOT NULL,
    resolved_at TIMESTAMPTZ NOT NULL DEFAULT clock_timestamp(),
    PRIMARY KEY (tenant_id, repository, payload_digest),
    FOREIGN KEY (tenant_id, repository, payload_digest)
        REFERENCES forgejo_status_inbox(tenant_id, repository, payload_digest)
);
