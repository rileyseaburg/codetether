ALTER TABLE forgejo_owner_pending
    ADD COLUMN phase TEXT NOT NULL DEFAULT 'pending'
    CHECK (phase IN ('pending', 'cancelled'));
ALTER TABLE forgejo_owner_pending DROP CONSTRAINT forgejo_owner_pending_pkey;
ALTER TABLE forgejo_owner_pending ADD PRIMARY KEY (tenant_id, owner_task_id, attempt, phase);
