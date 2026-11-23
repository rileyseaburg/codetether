-- One durable merge intent per PR, across workflow operation keys. A changed
-- head or a crashed sender must not silently create a second merge attempt.
CREATE TABLE github_merge_intents (
    tenant_id TEXT NOT NULL,
    installation_id BIGINT NOT NULL CHECK (installation_id > 0),
    repository TEXT NOT NULL,
    operation TEXT NOT NULL,
    workspace_id TEXT NOT NULL,
    worker TEXT NOT NULL,
    model TEXT NOT NULL,
    pr_number BIGINT NOT NULL CHECK (pr_number > 0),
    head_sha TEXT NOT NULL CHECK (head_sha ~ '^[0-9a-f]{40}$'),
    method TEXT NOT NULL CHECK (method IN ('merge','squash','rebase')),
    title TEXT NOT NULL CHECK (octet_length(title) <= 1024),
    message TEXT NOT NULL CHECK (octet_length(message) <= 60000),
    attempt TEXT NOT NULL UNIQUE,
    state TEXT NOT NULL CHECK (state IN ('reserved','merged','unknown','rejected')),
    merge_sha TEXT CHECK (merge_sha ~ '^[0-9a-f]{40}$'),
    rejection_status INTEGER,
    created_at TIMESTAMPTZ NOT NULL DEFAULT NOW(),
    updated_at TIMESTAMPTZ NOT NULL DEFAULT NOW(),
    PRIMARY KEY (tenant_id, installation_id, repository, operation),
    UNIQUE (tenant_id, installation_id, repository, pr_number),
    CHECK ((state = 'merged') = (merge_sha IS NOT NULL)),
    CHECK ((state = 'rejected') = (rejection_status IS NOT NULL))
);
