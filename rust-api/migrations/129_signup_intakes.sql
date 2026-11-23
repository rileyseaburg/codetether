-- No passwords or API secrets: those are held in the referenced Vault bundle.
CREATE TABLE signup_intakes (
 request_key TEXT PRIMARY KEY,
 operation_id TEXT NOT NULL UNIQUE,
 user_id TEXT NOT NULL UNIQUE,
 tenant_id TEXT NOT NULL UNIQUE,
 vault_reference TEXT NOT NULL UNIQUE,
 public_input JSONB NOT NULL,
 created_at TIMESTAMPTZ NOT NULL DEFAULT clock_timestamp()
);
