-- Scheduling only: this timestamp never grants permission to repeat a POST.
ALTER TABLE github_review_publications ADD COLUMN last_recovery_at TIMESTAMPTZ;
