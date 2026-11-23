CREATE TABLE IF NOT EXISTS marketing_playbook_steps (
    run_id TEXT NOT NULL REFERENCES marketing_playbook_runs(id) ON DELETE CASCADE,
    step_name TEXT NOT NULL,
    action TEXT NOT NULL,
    status TEXT NOT NULL CHECK (status IN ('started','success','rejected','unknown')),
    started_at TIMESTAMPTZ NOT NULL,
    completed_at TIMESTAMPTZ,
    result JSONB,
    PRIMARY KEY (run_id,step_name)
);
