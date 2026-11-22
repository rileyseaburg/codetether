-- Advertised routing hints only; ownership remains in workspaces.worker_id.
ALTER TABLE workers ADD COLUMN IF NOT EXISTS advertised_workspaces JSONB NOT NULL DEFAULT '[]'::jsonb;
