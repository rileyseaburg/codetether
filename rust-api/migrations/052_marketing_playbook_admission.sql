CREATE TABLE IF NOT EXISTS marketing_playbook_daily_runs (
    playbook TEXT NOT NULL,
    run_day DATE NOT NULL,
    executions INTEGER NOT NULL CHECK (executions BETWEEN 1 AND 3),
    PRIMARY KEY (playbook,run_day)
);
CREATE TABLE IF NOT EXISTS marketing_playbook_runs (
    id TEXT PRIMARY KEY,
    playbook TEXT NOT NULL,
    actor_tenant_id TEXT NOT NULL REFERENCES tenants(id),
    actor_user_id TEXT NOT NULL,
    trigger_data JSONB NOT NULL DEFAULT '{}',
    status TEXT NOT NULL DEFAULT 'admitted'
        CHECK (status IN ('admitted','running','completed','failed','unknown')),
    started_at TIMESTAMPTZ NOT NULL,
    completed_at TIMESTAMPTZ,
    result JSONB
);
CREATE INDEX IF NOT EXISTS idx_marketing_playbook_started ON marketing_playbook_runs(started_at);
