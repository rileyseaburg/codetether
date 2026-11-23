-- Claims commit before remote tenant billing mutations; ambiguous claims block
-- subsequent mutations until explicitly reconciled.
CREATE TABLE IF NOT EXISTS tenant_billing_operations (
    id TEXT PRIMARY KEY,
    actor_id TEXT NOT NULL,
    tenant_id TEXT NOT NULL REFERENCES tenants(id),
    kind TEXT NOT NULL CHECK (kind IN ('customer','checkout','portal','cancel','change')),
    request JSONB NOT NULL CHECK (jsonb_typeof(request)='object'),
    expected_customer TEXT,
    expected_subscription TEXT,
    status TEXT NOT NULL CHECK (status IN ('running','completed','unknown','rejected')),
    result JSONB CHECK (result IS NULL OR jsonb_typeof(result)='object'),
    created_at TIMESTAMPTZ NOT NULL,
    updated_at TIMESTAMPTZ NOT NULL
);
CREATE UNIQUE INDEX IF NOT EXISTS tenant_billing_customer_once
    ON tenant_billing_operations(tenant_id,COALESCE(expected_customer,'')) WHERE kind='customer';
CREATE INDEX IF NOT EXISTS tenant_billing_unresolved
    ON tenant_billing_operations(tenant_id) WHERE status IN ('running','unknown');
