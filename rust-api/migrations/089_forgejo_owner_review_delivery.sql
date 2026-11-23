ALTER TABLE forgejo_review_decisions
    ADD COLUMN review_gateway TEXT,
    ADD COLUMN review_state TEXT CHECK(review_state IN ('posting','delivered')),
    ADD COLUMN review_id BIGINT CHECK(review_id > 0),
    ADD CONSTRAINT owner_review_receipt CHECK (
        (review_state IS NULL AND review_gateway IS NULL AND review_id IS NULL)
        OR (review_state='posting' AND review_gateway IS NOT NULL AND review_id IS NULL)
        OR (review_state='delivered' AND review_gateway IS NOT NULL AND review_id IS NOT NULL)
    );
