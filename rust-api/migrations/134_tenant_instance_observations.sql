ALTER TABLE tenants ADD COLUMN IF NOT EXISTS instance_cluster_key TEXT;
ALTER TABLE tenants ADD COLUMN IF NOT EXISTS instance_provisioning_status TEXT;
ALTER TABLE tenants ADD COLUMN IF NOT EXISTS instance_observed_at TIMESTAMPTZ;
COMMENT ON COLUMN tenants.instance_provisioning_status IS 'Native provisioning observation; controller_ready does not imply public application reachability';
COMMENT ON COLUMN tenants.instance_observed_at IS 'Time of the last completed native controller observation; NULL while an attempt is pending';
