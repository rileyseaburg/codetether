ALTER TABLE github_check_publications ADD COLUMN permission_denied BOOLEAN NOT NULL DEFAULT FALSE;
ALTER TABLE github_check_publications ADD CONSTRAINT github_check_permission_rejection
    CHECK (NOT permission_denied OR (state='rejected' AND rejection_status=403));
