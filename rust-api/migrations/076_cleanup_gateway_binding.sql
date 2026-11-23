-- Older records remain unbound and require explicit reconciliation.
ALTER TABLE knative_cleanup_operations ADD COLUMN IF NOT EXISTS kube_address TEXT;
