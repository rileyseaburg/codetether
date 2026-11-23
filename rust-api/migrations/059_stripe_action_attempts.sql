ALTER TABLE stripe_instance_actions DROP CONSTRAINT stripe_instance_actions_status_check;
ALTER TABLE stripe_instance_actions ADD CONSTRAINT stripe_instance_actions_status_check CHECK (status IN ('pending','running','unknown','completed'));
ALTER TABLE stripe_instance_actions ADD COLUMN attempted_at TIMESTAMPTZ;
ALTER TABLE stripe_instance_actions ADD COLUMN outcome TEXT;
