-- Anchor retry windows for completed owners created before native finalization
-- recorded completion time. Do not move an existing completion timestamp.
UPDATE tasks
SET completed_at=COALESCE(updated_at,created_at)
WHERE completed_at IS NULL
  AND status IN ('completed','failed','cancelled')
  AND metadata->>'source'='forgejo-review-owner'
  AND metadata->>'review_owner'='true';
