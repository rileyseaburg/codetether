-- A reservation never expires automatically: GitHub comment POSTs have no
-- idempotency key, so a crashed publisher requires remote reconciliation.
CREATE TABLE github_comment_publications (
    tenant_id TEXT NOT NULL,
    installation_id BIGINT NOT NULL CHECK (installation_id > 0),
    repository TEXT NOT NULL,
    operation TEXT NOT NULL,
    workspace_id TEXT NOT NULL,
    worker TEXT NOT NULL,
    model TEXT NOT NULL,
    issue_number BIGINT NOT NULL CHECK (issue_number > 0),
    body TEXT NOT NULL CHECK (octet_length(body) BETWEEN 1 AND 60000),
    attempt TEXT NOT NULL UNIQUE,
    state TEXT NOT NULL CHECK (state IN ('reserved','sent','unknown','rejected')),
    comment_id BIGINT CHECK (comment_id > 0),
    rejection_status INTEGER,
    created_at TIMESTAMPTZ NOT NULL DEFAULT NOW(),
    updated_at TIMESTAMPTZ NOT NULL DEFAULT NOW(),
    PRIMARY KEY (tenant_id, installation_id, repository, operation),
    CHECK ((state = 'sent') = (comment_id IS NOT NULL)),
    CHECK ((state = 'rejected') = (rejection_status IS NOT NULL))
);
