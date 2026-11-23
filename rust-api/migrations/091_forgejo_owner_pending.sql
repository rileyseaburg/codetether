CREATE TABLE forgejo_owner_pending (
    tenant_id TEXT NOT NULL,
    owner_task_id TEXT NOT NULL,
    attempt BIGINT NOT NULL CHECK(attempt > 0),
    repository TEXT NOT NULL,
    pr_number BIGINT NOT NULL CHECK(pr_number > 0),
    head_sha TEXT NOT NULL,
    gateway TEXT NOT NULL,
    target_url TEXT NOT NULL,
    state TEXT NOT NULL CHECK(state IN ('posting','delivered')),
    status_id BIGINT CHECK(status_id > 0),
    PRIMARY KEY(tenant_id,owner_task_id,attempt),
    CHECK((state='posting' AND status_id IS NULL) OR (state='delivered' AND status_id IS NOT NULL))
);
