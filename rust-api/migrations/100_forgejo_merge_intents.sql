CREATE TABLE forgejo_merge_intents (
    tenant_id TEXT NOT NULL,
    repository TEXT NOT NULL,
    pr_number BIGINT NOT NULL CHECK (pr_number > 0),
    binding JSONB NOT NULL,
    request JSONB NOT NULL,
    state TEXT NOT NULL CHECK (state IN ('posting', 'merged')),
    receipt JSONB,
    created_at TIMESTAMPTZ NOT NULL DEFAULT NOW(),
    updated_at TIMESTAMPTZ NOT NULL DEFAULT NOW(),
    PRIMARY KEY (tenant_id, repository, pr_number),
    CHECK ((state='posting' AND receipt IS NULL) OR (state='merged' AND receipt IS NOT NULL))
);
