-- Distinguish public signup enrollment from provisioning an existing account.
ALTER TABLE tenant_provisioning_operations
 ADD COLUMN signup_enrollment BOOLEAN NOT NULL DEFAULT FALSE;
