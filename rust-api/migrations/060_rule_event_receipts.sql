-- Receipt and rule effects share a transaction, including deliberate skips.
CREATE TABLE IF NOT EXISTS rule_event_receipts (
    source TEXT NOT NULL,
    event_id TEXT NOT NULL,
    rule_id TEXT NOT NULL,
    tenant_id TEXT NOT NULL,
    planned_run_id TEXT NOT NULL,
    planned_task_id TEXT NOT NULL,
    processed_at TIMESTAMPTZ NOT NULL,
    PRIMARY KEY (source,event_id,rule_id)
);
