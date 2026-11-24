CREATE TABLE forgejo_triage_intents (
    tenant_id TEXT NOT NULL,
    repository TEXT NOT NULL,
    delivery_key TEXT NOT NULL,
    attempt BIGINT NOT NULL CHECK (attempt > 0),
    code_task_id TEXT NOT NULL,
    gateway TEXT NOT NULL,
    issue_number BIGINT NOT NULL CHECK (issue_number > 0),
    verdict TEXT NOT NULL CHECK (verdict IN ('proceed', 'duplicate', 'not_needed')),
    duplicate_number BIGINT,
    comment_body TEXT,
    created_at TIMESTAMPTZ NOT NULL DEFAULT NOW(),
    PRIMARY KEY (tenant_id, repository, delivery_key, attempt),
    FOREIGN KEY (tenant_id, repository, delivery_key)
        REFERENCES forgejo_workflow_journal(tenant_id, repository, delivery_key),
    CHECK ((verdict = 'duplicate' AND duplicate_number IS NOT NULL AND duplicate_number > 0 AND duplicate_number <> issue_number)
        OR (verdict <> 'duplicate' AND duplicate_number IS NULL)),
    CHECK ((verdict = 'proceed' AND comment_body IS NULL)
        OR (verdict <> 'proceed' AND comment_body IS NOT NULL))
);
