-- User and tenant handlers must finish independently before overall completion.
ALTER TABLE stripe_webhook_inbox ADD COLUMN IF NOT EXISTS user_processed_at TIMESTAMPTZ;
