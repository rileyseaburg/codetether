CREATE TABLE github_check_publications (
    tenant_id TEXT NOT NULL,
    installation_id BIGINT NOT NULL CHECK (installation_id > 0),
    repository TEXT NOT NULL,
    operation TEXT NOT NULL,
    workspace_id TEXT NOT NULL,
    worker TEXT NOT NULL,
    model TEXT NOT NULL,
    external_id TEXT NOT NULL,
    app_slug TEXT NOT NULL,
    commit_sha TEXT NOT NULL CHECK (commit_sha ~ '^[0-9a-f]{40}$'),
    existing_id BIGINT CHECK (existing_id > 0),
    payload JSONB NOT NULL CHECK (jsonb_typeof(payload) = 'object'),
    attempt TEXT NOT NULL UNIQUE,
    state TEXT NOT NULL CHECK (state IN ('reserved','sent','unknown','rejected')),
    check_id BIGINT CHECK (check_id > 0),
    rejection_status INTEGER,
    created_at TIMESTAMPTZ NOT NULL DEFAULT NOW(),
    updated_at TIMESTAMPTZ NOT NULL DEFAULT NOW(),
    PRIMARY KEY (tenant_id, installation_id, repository, operation),
    CHECK ((state = 'sent') = (check_id IS NOT NULL)),
    CHECK ((state = 'rejected') = (rejection_status IS NOT NULL)),
    CHECK (existing_id IS NULL OR check_id IS NULL OR existing_id = check_id)
);
-- One creation per task, and no concurrent/uncertain updates to that task's check.
CREATE UNIQUE INDEX github_check_creation ON github_check_publications
    (tenant_id,installation_id,repository,external_id) WHERE existing_id IS NULL;
CREATE UNIQUE INDEX github_check_inflight ON github_check_publications
    (tenant_id,installation_id,repository,external_id) WHERE state IN ('reserved','unknown');
CREATE UNIQUE INDEX github_check_created_receipt ON github_check_publications
    (tenant_id,installation_id,repository,check_id) WHERE existing_id IS NULL AND check_id IS NOT NULL;
