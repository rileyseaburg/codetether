-- Every status mutation, including recovery/cancellation, shares its audit commit.
-- The database role is the actor; lease ownership is context, not proof of the
-- human or worker identity that requested a change.
-- Legacy task_runs.status is nullable; preserve NULL without inventing a state.
ALTER TABLE task_status_audit ALTER COLUMN old_status DROP NOT NULL;
ALTER TABLE task_status_audit ALTER COLUMN new_status DROP NOT NULL;

CREATE OR REPLACE FUNCTION codetether_audit_task_run_status()
RETURNS trigger LANGUAGE plpgsql AS $$
BEGIN
    INSERT INTO task_status_audit
        (task_run_id, old_status, new_status, actor, reason, transition_metadata)
    VALUES
        (NEW.id, OLD.status, NEW.status, current_user,
         'task_runs.status changed',
         jsonb_build_object('source', 'task_runs_trigger',
                            'tenant_id', NEW.tenant_id,
                            'task_id', NEW.task_id,
                            'lease_owner', NEW.lease_owner));
    RETURN NEW;
END;
$$;

DROP TRIGGER IF EXISTS codetether_task_run_status_audit ON task_runs;
CREATE TRIGGER codetether_task_run_status_audit
AFTER UPDATE OF status ON task_runs
FOR EACH ROW WHEN (OLD.status IS DISTINCT FROM NEW.status)
EXECUTE FUNCTION codetether_audit_task_run_status();
