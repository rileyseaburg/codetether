CREATE TABLE IF NOT EXISTS conversion_deliveries (
    conversion_id TEXT NOT NULL REFERENCES conversion_events(id) ON DELETE CASCADE,
    target TEXT NOT NULL CHECK (target IN ('funnel','google')),
    state TEXT NOT NULL CHECK (state IN ('sending','delivered','rejected','unknown')),
    attempted_at TIMESTAMPTZ NOT NULL,
    PRIMARY KEY (conversion_id,target)
);
