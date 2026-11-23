-- Context identity belongs to the server, never to mutable worker metadata.
ALTER TABLE tasks ADD COLUMN IF NOT EXISTS a2a_context_id TEXT REFERENCES tasks(id)
    CHECK (a2a_context_id IS NULL OR length(a2a_context_id) BETWEEN 1 AND 1024);
ALTER TABLE tasks ADD COLUMN IF NOT EXISTS a2a_input_text TEXT
    CHECK (a2a_input_text IS NULL OR octet_length(a2a_input_text) <= 1048576);
CREATE INDEX IF NOT EXISTS idx_tasks_a2a_context ON tasks(tenant_id,workspace_id,a2a_context_id,created_at,id);
CREATE OR REPLACE FUNCTION preserve_a2a_context() RETURNS trigger LANGUAGE plpgsql AS $$
BEGIN
    IF NEW.a2a_context_id IS DISTINCT FROM OLD.a2a_context_id
        OR NEW.a2a_input_text IS DISTINCT FROM OLD.a2a_input_text THEN
        RAISE EXCEPTION 'A2A context identity is immutable';
    END IF;
    RETURN NEW;
END;
$$;
DROP TRIGGER IF EXISTS preserve_a2a_context ON tasks;
CREATE TRIGGER preserve_a2a_context BEFORE UPDATE OF a2a_context_id,a2a_input_text ON tasks
    FOR EACH ROW EXECUTE FUNCTION preserve_a2a_context();
