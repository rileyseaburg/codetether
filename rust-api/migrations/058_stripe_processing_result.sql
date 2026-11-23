ALTER TABLE stripe_webhook_inbox ADD COLUMN IF NOT EXISTS processing_result JSONB;
