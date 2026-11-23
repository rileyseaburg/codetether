-- Persist before any remote creation. Unknown attempts are never auto-replayed.
CREATE TABLE IF NOT EXISTS stripe_creation_operations (
    id TEXT PRIMARY KEY,
    user_id TEXT NOT NULL REFERENCES users(id),
    tenant_id TEXT NOT NULL REFERENCES tenants(id),
    kind TEXT NOT NULL CHECK (kind IN ('customer','checkout','portal')),
    request JSONB NOT NULL CHECK (jsonb_typeof(request)='object'),
    expected_customer TEXT,
    status TEXT NOT NULL CHECK (status IN ('running','completed','unknown','rejected')),
    result JSONB CHECK (result IS NULL OR jsonb_typeof(result)='object'),
    created_at TIMESTAMPTZ NOT NULL,
    updated_at TIMESTAMPTZ NOT NULL
);
-- Customer creation is singleton per user; ambiguous attempts require reconciliation.
CREATE UNIQUE INDEX IF NOT EXISTS stripe_creation_customer_once
    ON stripe_creation_operations(user_id) WHERE kind='customer';
