-- NULL records a Service confirmed absent during discovery.
ALTER TABLE knative_cleanup_operations ALTER COLUMN service_uid DROP NOT NULL;
