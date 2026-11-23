-- Historic messages have no trustworthy tenant binding. Preserve them, but do
-- not expose them through tenant APIs until an explicit import assigns owners.
ALTER TABLE monitor_messages ADD COLUMN IF NOT EXISTS tenant_id TEXT REFERENCES tenants(id);
ALTER TABLE monitor_messages ADD COLUMN IF NOT EXISTS cursor BIGSERIAL;
CREATE UNIQUE INDEX IF NOT EXISTS monitor_messages_cursor_unique ON monitor_messages(cursor);
CREATE INDEX IF NOT EXISTS monitor_messages_tenant_cursor ON monitor_messages(tenant_id,cursor);
