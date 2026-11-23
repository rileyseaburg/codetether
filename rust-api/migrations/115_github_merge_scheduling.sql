-- Scheduling only. This cursor never grants permission to retry a merge intent.
ALTER TABLE github_review_admissions ADD COLUMN last_merge_check_at TIMESTAMPTZ;
