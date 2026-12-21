ALTER TABLE tenants ADD COLUMN sessions_stopped boolean NOT NULL DEFAULT false;

CREATE TABLE tenant_session_stop_events (
    id bigint GENERATED ALWAYS AS IDENTITY PRIMARY KEY,
    tenant_id text NOT NULL REFERENCES tenants(id),
    actor_id text NOT NULL,
    enabled boolean NOT NULL,
    changed_at timestamptz NOT NULL DEFAULT clock_timestamp()
);

-- A late transcript or worker sync must not resurrect an active session.
CREATE FUNCTION codetether_session_stop_guard() RETURNS trigger LANGUAGE plpgsql AS $$
DECLARE
    owner_id text;
    stopped boolean;
BEGIN
    IF NEW.worker_status IN ('completed','terminated','cancelled','failed','stopped') THEN
        RETURN NEW;
    END IF;
    IF NEW.workspace_id IS NULL THEN
        owner_id := NEW.tenant_id;
    ELSE
        SELECT tenant_id INTO owner_id FROM workspaces
        WHERE id = NEW.workspace_id AND (NEW.tenant_id IS NULL OR tenant_id = NEW.tenant_id);
    END IF;
    SELECT sessions_stopped INTO stopped FROM tenants WHERE id = owner_id FOR SHARE;
    IF stopped THEN NEW.worker_status := 'stopped'; END IF;
    RETURN NEW;
END;
$$;
CREATE TRIGGER session_stop_guard BEFORE INSERT OR UPDATE OF worker_status ON sessions
FOR EACH ROW EXECUTE FUNCTION codetether_session_stop_guard();
