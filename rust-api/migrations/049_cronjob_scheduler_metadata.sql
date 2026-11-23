ALTER TABLE cronjobs ADD COLUMN IF NOT EXISTS scheduler_namespace TEXT;
ALTER TABLE cronjobs ADD COLUMN IF NOT EXISTS scheduler_resource_name TEXT;
ALTER TABLE cronjobs ADD COLUMN IF NOT EXISTS scheduler_last_synced_at TIMESTAMPTZ;
