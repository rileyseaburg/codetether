CREATE EXTENSION IF NOT EXISTS pgcrypto;
-- Migration: Add tenant email settings table
-- V007__tenant_email_settings.sql

-- Create tenant email settings table
CREATE TABLE IF NOT EXISTS tenant_email_settings (
    tenant_id TEXT PRIMARY KEY REFERENCES tenants(id),
    provider TEXT NOT NULL DEFAULT 'sendgrid',
    -- Encrypted credentials (AES-256 via pgp_sym_encrypt)
    api_key_encrypted TEXT NOT NULL,
    from_email TEXT NOT NULL,
    from_name TEXT,
    reply_to_domain TEXT,
    -- Provider-specific settings (JSON for flexibility)
    provider_settings JSONB DEFAULT '{}'::jsonb,
    -- Feature flags
    enabled BOOLEAN DEFAULT true,
    -- Rate limiting
    daily_limit INTEGER DEFAULT 1000,
    emails_sent_today INTEGER DEFAULT 0,
    last_reset_date DATE DEFAULT CURRENT_DATE,
    -- Timestamps
    created_at TIMESTAMPTZ DEFAULT NOW(),
    updated_at TIMESTAMPTZ DEFAULT NOW()
);

-- Create index for tenant lookups
CREATE INDEX IF NOT EXISTS idx_tenant_email_settings_tenant 
ON tenant_email_settings(tenant_id);

-- Create index for enabled status
CREATE INDEX IF NOT EXISTS idx_tenant_email_settings_enabled 
ON tenant_email_settings(enabled) WHERE enabled = true;

-- Enable RLS
ALTER TABLE tenant_email_settings ENABLE ROW LEVEL SECURITY;

-- RLS Policy: Tenants can only see their own settings
DROP POLICY IF EXISTS tenant_email_settings_isolation ON tenant_email_settings;
CREATE POLICY tenant_email_settings_isolation ON tenant_email_settings
    FOR ALL
    USING (tenant_id = current_setting('app.current_tenant_id', true));

-- Create function to update updated_at timestamp
CREATE OR REPLACE FUNCTION update_tenant_email_settings_updated_at()
RETURNS TRIGGER AS $$
BEGIN
    NEW.updated_at = NOW();
    RETURN NEW;
END;
$$ LANGUAGE plpgsql;

-- Create trigger for updated_at
DROP TRIGGER IF EXISTS tenant_email_settings_updated_at ON tenant_email_settings;
CREATE TRIGGER tenant_email_settings_updated_at
    BEFORE UPDATE ON tenant_email_settings
    FOR EACH ROW
    EXECUTE FUNCTION update_tenant_email_settings_updated_at();

-- Create function to reset daily email counters
CREATE OR REPLACE FUNCTION reset_daily_email_counters()
RETURNS void AS $$
BEGIN
    UPDATE tenant_email_settings
    SET emails_sent_today = 0,
        last_reset_date = CURRENT_DATE
    WHERE last_reset_date < CURRENT_DATE;
END;
$$ LANGUAGE plpgsql;

