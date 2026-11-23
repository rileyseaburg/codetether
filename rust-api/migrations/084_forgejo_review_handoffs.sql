-- A handoff receipt is valid only for the configured gateway it acknowledged.
ALTER TABLE forgejo_review_admissions ADD COLUMN handoff_gateway TEXT;
