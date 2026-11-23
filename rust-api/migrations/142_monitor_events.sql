CREATE TABLE IF NOT EXISTS monitor_events (
    cursor BIGSERIAL PRIMARY KEY,
    tenant_id TEXT NOT NULL REFERENCES tenants(id),
    event_name TEXT NOT NULL CHECK (event_name IN ('message','agent_status')),
    payload JSONB NOT NULL CHECK (jsonb_typeof(payload)='object'),
    created_at TIMESTAMPTZ NOT NULL DEFAULT clock_timestamp()
);
CREATE INDEX IF NOT EXISTS monitor_events_tenant_cursor ON monitor_events(tenant_id,cursor);

-- The lock precedes event cursor allocation. Commit ordering is therefore
-- serialized per tenant, including writes outside the native API helpers.
CREATE OR REPLACE FUNCTION codetether_monitor_message_event() RETURNS trigger
LANGUAGE plpgsql AS $$
BEGIN
    IF NEW.tenant_id IS NULL THEN RETURN NEW; END IF;
    PERFORM id FROM tenants WHERE id=NEW.tenant_id FOR UPDATE;
    INSERT INTO monitor_events(tenant_id,event_name,payload)
    VALUES (NEW.tenant_id,'message',jsonb_build_object(
        'type',NEW.type,'agent_name',NEW.agent_name,'content',NEW.content,
        'metadata',NEW.metadata,'response_time',NEW.response_time,
        'tokens',NEW.tokens,'error',NEW.error,'timestamp',NEW.timestamp));
    RETURN NEW;
END;
$$;
CREATE TRIGGER monitor_message_event AFTER INSERT ON monitor_messages
FOR EACH ROW EXECUTE FUNCTION codetether_monitor_message_event();

CREATE OR REPLACE FUNCTION codetether_monitor_agent_event() RETURNS trigger
LANGUAGE plpgsql AS $$
BEGIN
    PERFORM id FROM tenants WHERE id=NEW.tenant_id FOR UPDATE;
    INSERT INTO monitor_events(tenant_id,event_name,payload)
    VALUES (NEW.tenant_id,'agent_status',jsonb_build_object(
        'agent_id',NEW.id,'name',NEW.name,'status',NEW.status,
        'messages_count',NEW.messages_count));
    RETURN NEW;
END;
$$;
CREATE TRIGGER monitor_agent_event AFTER INSERT OR UPDATE ON monitor_agents
FOR EACH ROW EXECUTE FUNCTION codetether_monitor_agent_event();
