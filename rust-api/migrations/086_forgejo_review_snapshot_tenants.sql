ALTER TABLE forgejo_review_snapshots ADD COLUMN tenant_id TEXT;
UPDATE forgejo_review_snapshots s SET tenant_id=t.tenant_id FROM tasks t WHERE t.id=s.owner_task_id;
CREATE INDEX forgejo_review_snapshots_tenant ON forgejo_review_snapshots(tenant_id,owner_task_id);
