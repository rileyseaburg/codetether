CREATE TABLE IF NOT EXISTS marketing_automation_quota (
    singleton BOOLEAN PRIMARY KEY DEFAULT TRUE CHECK (singleton),
    week_start TIMESTAMPTZ NOT NULL,
    reserved INTEGER NOT NULL DEFAULT 0 CHECK (reserved>=0)
);
CREATE TABLE IF NOT EXISTS marketing_automation_runs (
    id TEXT PRIMARY KEY,
    tenant_id TEXT NOT NULL REFERENCES tenants(id),
    actor_id TEXT NOT NULL,
    started_at TIMESTAMPTZ NOT NULL,
    completed_at TIMESTAMPTZ,
    status TEXT NOT NULL CHECK (status IN ('running','completed','failed','unknown')),
    result JSONB
);
CREATE TABLE IF NOT EXISTS marketing_automation_actions (
    run_id TEXT NOT NULL REFERENCES marketing_automation_runs(id),
    action TEXT NOT NULL,
    status TEXT NOT NULL CHECK (status IN ('started','success','rejected','unknown')),
    started_at TIMESTAMPTZ NOT NULL,
    completed_at TIMESTAMPTZ,
    result JSONB,
    PRIMARY KEY (run_id,action)
);
CREATE INDEX IF NOT EXISTS marketing_automation_unresolved ON marketing_automation_runs(status)
    WHERE status IN ('running','unknown');
