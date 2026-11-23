-- Earlier bootstrap schemas used `error` and omitted output/created_at.
-- Add response fields without rewriting existing job/run identifiers.
ALTER TABLE cronjob_runs ADD COLUMN IF NOT EXISTS output TEXT;
ALTER TABLE cronjob_runs ADD COLUMN IF NOT EXISTS error_message TEXT;
ALTER TABLE cronjob_runs ADD COLUMN IF NOT EXISTS created_at TIMESTAMPTZ;
UPDATE cronjob_runs r SET error_message=to_jsonb(r)->>'error'
WHERE error_message IS NULL AND to_jsonb(r)->>'error' IS NOT NULL;
UPDATE cronjob_runs SET created_at=started_at WHERE created_at IS NULL;
ALTER TABLE cronjob_runs ALTER COLUMN created_at SET DEFAULT NOW();
