CREATE TABLE forgejo_review_chunk_admissions (
    tenant_id TEXT NOT NULL,
    owner_task_id TEXT NOT NULL,
    attempt BIGINT NOT NULL CHECK (attempt > 0),
    chunk_index INTEGER NOT NULL CHECK (chunk_index BETWEEN 1 AND 128),
    task_id TEXT NOT NULL UNIQUE,
    run_id TEXT NOT NULL UNIQUE,
    request JSONB NOT NULL,
    created_at TIMESTAMPTZ NOT NULL DEFAULT NOW(),
    PRIMARY KEY (tenant_id,owner_task_id,attempt,chunk_index)
);
