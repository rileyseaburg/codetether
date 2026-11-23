-- NULL means the named Trigger was confirmed absent during discovery.
ALTER TABLE knative_cleanup_operations ALTER COLUMN trigger_uid DROP NOT NULL;
