ALTER TABLE forgejo_workflow_journal ADD COLUMN remediation BOOLEAN NOT NULL DEFAULT FALSE;
ALTER TABLE forgejo_workflow_journal DROP CONSTRAINT forgejo_workflow_journal_tenant_id_repository_delivery_key_fkey;
ALTER TABLE forgejo_workflow_journal ADD COLUMN issue_delivery_key TEXT
    GENERATED ALWAYS AS (CASE WHEN NOT remediation THEN delivery_key END) STORED;
ALTER TABLE forgejo_workflow_journal ADD COLUMN remediation_head_sha TEXT
    GENERATED ALWAYS AS (CASE WHEN remediation THEN delivery_key END) STORED;
ALTER TABLE forgejo_workflow_journal ADD FOREIGN KEY (tenant_id, repository, issue_delivery_key)
    REFERENCES forgejo_task_creation(tenant_id, repository, delivery_key);
ALTER TABLE forgejo_workflow_journal ADD FOREIGN KEY (tenant_id, repository, remediation_head_sha)
    REFERENCES forgejo_remediation_creation(tenant_id, repository, head_sha);
ALTER TABLE forgejo_workflow_journal ADD CHECK (NOT remediation OR is_pr);
