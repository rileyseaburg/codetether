ALTER TABLE github_incident_reports ADD COLUMN plan JSONB
    CHECK (plan IS NULL OR jsonb_typeof(plan) = 'object');
