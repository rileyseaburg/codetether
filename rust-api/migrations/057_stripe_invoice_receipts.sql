CREATE TABLE IF NOT EXISTS stripe_invoice_receipts (
    event_id TEXT PRIMARY KEY REFERENCES stripe_webhook_inbox(event_id),
    invoice_id TEXT NOT NULL,
    customer_id TEXT NOT NULL,
    tenant_id TEXT REFERENCES tenants(id),
    event_type TEXT NOT NULL CHECK (event_type IN ('invoice.paid','invoice.payment_failed')),
    amount_cents BIGINT NOT NULL CHECK (amount_cents >= 0),
    currency TEXT NOT NULL,
    attempt_count BIGINT NOT NULL CHECK (attempt_count >= 0),
    recorded_at TIMESTAMPTZ NOT NULL
);
