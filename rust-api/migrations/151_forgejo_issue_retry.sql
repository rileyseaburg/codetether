ALTER TABLE forgejo_issue_inbox
    ADD COLUMN dispatch_attempts BIGINT NOT NULL DEFAULT 0 CHECK (dispatch_attempts >= 0),
    ADD COLUMN next_dispatch_at TIMESTAMPTZ NOT NULL DEFAULT NOW();
CREATE INDEX forgejo_issue_due ON forgejo_issue_inbox
    (tenant_id, repository, workspace_id, next_dispatch_at, received_at);
