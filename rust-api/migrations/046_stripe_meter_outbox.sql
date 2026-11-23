-- Freeze each usage record's reporting identity and payload before network I/O.
-- The legacy stripe_reported flag changes only after downstream acceptance.
CREATE TABLE IF NOT EXISTS stripe_meter_outbox (
    id UUID PRIMARY KEY DEFAULT gen_random_uuid(),
    usage_id BIGINT NOT NULL UNIQUE REFERENCES token_usage(id),
    tenant_id TEXT NOT NULL REFERENCES tenants(id),
    customer_id TEXT NOT NULL,
    event_name TEXT NOT NULL,
    micro_cents BIGINT NOT NULL CHECK (micro_cents > 0),
    event_timestamp BIGINT NOT NULL,
    state TEXT NOT NULL CHECK (state IN ('prepared','sending','accepted','reconcile')),
    attempt_count INTEGER NOT NULL DEFAULT 0 CHECK (attempt_count >= 0),
    first_attempt_at TIMESTAMPTZ,
    last_attempt_at TIMESTAMPTZ,
    accepted_at TIMESTAMPTZ,
    created_at TIMESTAMPTZ NOT NULL DEFAULT NOW(),
    CHECK (length(customer_id) BETWEEN 5 AND 255),
    CHECK (length(event_name) BETWEEN 1 AND 100)
);
CREATE INDEX IF NOT EXISTS stripe_meter_outbox_pending
    ON stripe_meter_outbox (tenant_id,state,created_at,id);
