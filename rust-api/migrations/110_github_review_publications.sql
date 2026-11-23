-- A reservation never expires automatically: GitHub review POSTs have no
-- idempotency key, so a crashed publisher requires remote reconciliation.
CREATE TABLE github_review_publications (
    tenant_id TEXT NOT NULL,
    installation_id BIGINT NOT NULL CHECK (installation_id > 0),
    repository TEXT NOT NULL,
    operation TEXT NOT NULL,
    workspace_id TEXT NOT NULL,
    worker TEXT NOT NULL,
    model TEXT NOT NULL,
    pr_number BIGINT NOT NULL CHECK (pr_number > 0),
    body TEXT NOT NULL CHECK (octet_length(body) BETWEEN 1 AND 60000),
    commit_sha TEXT NOT NULL CHECK (commit_sha ~ '^[0-9a-fA-F]{40}$'),
    event TEXT NOT NULL CHECK (event IN ('APPROVE','REQUEST_CHANGES','COMMENT')),
    attempt TEXT NOT NULL UNIQUE,
    state TEXT NOT NULL CHECK (state IN ('reserved','sent','unknown','rejected')),
    review_id BIGINT CHECK (review_id > 0),
    rejection_status INTEGER,
    created_at TIMESTAMPTZ NOT NULL DEFAULT NOW(),
    updated_at TIMESTAMPTZ NOT NULL DEFAULT NOW(),
    PRIMARY KEY (tenant_id, installation_id, repository, operation),
    CHECK ((state = 'sent') = (review_id IS NOT NULL)),
    CHECK ((state = 'rejected') = (rejection_status IS NOT NULL))
);

CREATE UNIQUE INDEX github_review_receipt_identity ON github_review_publications
    (tenant_id,installation_id,repository,review_id) WHERE review_id IS NOT NULL;
