-- Retain the exact resource identity targeted by administrative deletion.
ALTER TABLE admin_instance_operations ADD COLUMN IF NOT EXISTS namespace_uid TEXT;
