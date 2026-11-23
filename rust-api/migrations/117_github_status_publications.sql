-- Commit status POSTs are append-only; a crashed attempt must not be retried
-- merely because its lease or process expired.
CREATE TABLE github_status_publications (
    tenant_id TEXT NOT NULL,
    installation_id BIGINT NOT NULL CHECK (installation_id > 0),
    repository TEXT NOT NULL,
    operation TEXT NOT NULL,
    workspace_id TEXT NOT NULL,
    worker TEXT NOT NULL,
    model TEXT NOT NULL,
    commit_sha TEXT NOT NULL CHECK (commit_sha ~ '^[0-9a-f]{40}$'),
    payload JSONB NOT NULL CHECK (jsonb_typeof(payload) = 'object'),
    attempt TEXT NOT NULL UNIQUE,
    state TEXT NOT NULL CHECK (state IN ('reserved','sent','unknown','rejected')),
    status_id BIGINT CHECK (status_id > 0),
    rejection_status INTEGER,
    created_at TIMESTAMPTZ NOT NULL DEFAULT NOW(),
    updated_at TIMESTAMPTZ NOT NULL DEFAULT NOW(),
    PRIMARY KEY (tenant_id, installation_id, repository, operation),
    CHECK ((state = 'sent') = (status_id IS NOT NULL)),
    CHECK ((state = 'rejected') = (rejection_status IS NOT NULL))
);
CREATE UNIQUE INDEX github_status_receipt_identity ON github_status_publications
    (tenant_id,installation_id,repository,status_id) WHERE status_id IS NOT NULL;
