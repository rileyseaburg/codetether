-- Crash ingestion previously created this table on the first HTTP request.
-- Existing reports are retained; startup now owns schema creation.
CREATE TABLE IF NOT EXISTS crash_reports (
    id UUID PRIMARY KEY DEFAULT gen_random_uuid(),
    report_id TEXT,
    version TEXT,
    os TEXT,
    arch TEXT,
    error TEXT,
    backtrace TEXT,
    context JSONB,
    client_ts TIMESTAMPTZ,
    received_at TIMESTAMPTZ NOT NULL DEFAULT NOW()
);
CREATE INDEX IF NOT EXISTS idx_crash_reports_received
    ON crash_reports (received_at DESC);
