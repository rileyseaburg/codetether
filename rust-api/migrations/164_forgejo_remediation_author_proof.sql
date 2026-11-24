ALTER TABLE forgejo_remediation_inbox DROP CONSTRAINT forgejo_remediation_inbox_state_check;
ALTER TABLE forgejo_remediation_inbox ADD COLUMN author_proof JSONB;
ALTER TABLE forgejo_remediation_inbox ADD COLUMN author_verified_at TIMESTAMPTZ;
ALTER TABLE forgejo_remediation_inbox ADD CONSTRAINT forgejo_remediation_inbox_state_check CHECK (
    (state = 'pending_verification' AND author_proof IS NULL AND author_verified_at IS NULL)
    OR (state = 'author_verified' AND author_proof IS NOT NULL AND author_verified_at IS NOT NULL)
);
