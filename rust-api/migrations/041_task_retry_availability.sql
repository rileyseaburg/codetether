-- Durable backoff for native worker release retries.
ALTER TABLE tasks ADD COLUMN IF NOT EXISTS retry_available_at TIMESTAMPTZ;
CREATE INDEX IF NOT EXISTS idx_tasks_retry_available
    ON tasks(retry_available_at) WHERE status='pending' AND retry_available_at IS NOT NULL;
