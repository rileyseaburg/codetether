ALTER TABLE password_reset_deliveries DROP CONSTRAINT IF EXISTS password_reset_deliveries_phase_check;
ALTER TABLE password_reset_deliveries ADD CONSTRAINT password_reset_deliveries_phase_check
    CHECK (phase IN ('queued','sending','sent','superseded','rejected'));
