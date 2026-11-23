ALTER TABLE stripe_webhook_inbox ADD COLUMN IF NOT EXISTS tenant_processed_at TIMESTAMPTZ;
CREATE TABLE IF NOT EXISTS stripe_instance_actions (
    event_id TEXT PRIMARY KEY REFERENCES stripe_webhook_inbox(event_id),
    tenant_id TEXT NOT NULL REFERENCES tenants(id),
    namespace TEXT NOT NULL,
    action TEXT NOT NULL CHECK (action IN ('scale','suspend')),
    plan TEXT NOT NULL CHECK (plan IN ('free','pro','enterprise')),
    status TEXT NOT NULL DEFAULT 'pending' CHECK (status IN ('pending','completed')),
    created_at TIMESTAMPTZ NOT NULL,
    completed_at TIMESTAMPTZ
);
