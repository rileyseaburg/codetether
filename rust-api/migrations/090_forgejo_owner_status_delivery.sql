ALTER TABLE forgejo_review_decisions
    ADD COLUMN status_target_url TEXT,
    ADD COLUMN status_state TEXT CHECK(status_state IN ('posting','delivered')),
    ADD COLUMN status_id BIGINT CHECK(status_id > 0),
    ADD CONSTRAINT owner_status_receipt CHECK (
        (status_state IS NULL AND status_target_url IS NULL AND status_id IS NULL)
        OR (status_state='posting' AND status_target_url IS NOT NULL AND status_id IS NULL)
        OR (status_state='delivered' AND status_target_url IS NOT NULL AND status_id IS NOT NULL)
    );
