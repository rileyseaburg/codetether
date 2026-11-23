CREATE TABLE task_job_launches (
    tenant_id TEXT NOT NULL,
    task_id TEXT NOT NULL,
    gateway TEXT NOT NULL,
    namespace TEXT NOT NULL,
    job_name TEXT NOT NULL,
    workspace_id TEXT NOT NULL,
    manifest JSONB NOT NULL,
    state TEXT NOT NULL CHECK (state IN ('posting','created')),
    job_uid TEXT,
    observed_resource_version TEXT,
    created_at TIMESTAMPTZ NOT NULL DEFAULT NOW(),
    updated_at TIMESTAMPTZ NOT NULL DEFAULT NOW(),
    PRIMARY KEY (tenant_id,task_id),
    UNIQUE (gateway,namespace,job_name),
    CHECK ((state='posting' AND job_uid IS NULL AND observed_resource_version IS NULL)
        OR (state='created' AND job_uid IS NOT NULL AND observed_resource_version IS NOT NULL))
);
