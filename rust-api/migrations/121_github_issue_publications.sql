-- Issue creation POSTs are append-only; a crashed attempt must not be retried
-- merely because its lease or process expired.
CREATE TABLE github_issue_publications (
    tenant_id TEXT NOT NULL,
    installation_id BIGINT NOT NULL CHECK (installation_id > 0),
    repository TEXT NOT NULL,
    operation TEXT NOT NULL,
    workspace_id TEXT NOT NULL,
    worker TEXT NOT NULL,
    model TEXT NOT NULL,
    payload JSONB NOT NULL CHECK (jsonb_typeof(payload) = 'object'),
    attempt TEXT NOT NULL UNIQUE,
    state TEXT NOT NULL CHECK (state IN ('reserved','sent','unknown','rejected')),
    issue_id BIGINT CHECK (issue_id > 0),
    issue_number BIGINT CHECK (issue_number > 0),
    rejection_status INTEGER,
    created_at TIMESTAMPTZ NOT NULL DEFAULT NOW(),
    updated_at TIMESTAMPTZ NOT NULL DEFAULT NOW(),
    PRIMARY KEY (tenant_id, installation_id, repository, operation),
    CHECK ((state = 'sent') = (issue_id IS NOT NULL)),
    CHECK ((state = 'sent') = (issue_number IS NOT NULL)),
    CHECK ((state = 'rejected') = (rejection_status IS NOT NULL))
);
CREATE UNIQUE INDEX github_issue_receipt_identity ON github_issue_publications
    (tenant_id,installation_id,repository,issue_id) WHERE issue_id IS NOT NULL;

CREATE UNIQUE INDEX github_issue_number_identity ON github_issue_publications
    (tenant_id,installation_id,repository,issue_number) WHERE issue_number IS NOT NULL;
