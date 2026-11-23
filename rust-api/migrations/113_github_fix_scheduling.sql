-- Rotate stale/unverified reviews without changing task or publication state.
ALTER TABLE github_review_admissions ADD COLUMN last_fix_check_at TIMESTAMPTZ;
