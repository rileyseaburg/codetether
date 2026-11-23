CREATE TABLE IF NOT EXISTS agent_trigger_operations (
 tenant_id TEXT NOT NULL,
 user_id TEXT NOT NULL,
 workspace_id TEXT NOT NULL,
 operation_key TEXT NOT NULL,
 task_id TEXT NOT NULL UNIQUE,
 session_id TEXT NOT NULL,
 intent JSONB NOT NULL CHECK (jsonb_typeof(intent)='object'),
 plan JSONB NOT NULL CHECK (jsonb_typeof(plan)='object'),
 status TEXT NOT NULL DEFAULT 'running' CHECK (status IN ('running','unknown','completed')),
 phase TEXT NOT NULL DEFAULT 'admitted' CHECK (phase IN ('admitted','provisioning','provisioned','publishing','published')),
 receipts JSONB NOT NULL DEFAULT '{}' CHECK (jsonb_typeof(receipts)='object'),
 result JSONB CHECK (result IS NULL OR jsonb_typeof(result)='object'),
 created_at TIMESTAMPTZ NOT NULL DEFAULT NOW(),
 updated_at TIMESTAMPTZ NOT NULL DEFAULT NOW(),
 PRIMARY KEY (tenant_id,user_id,workspace_id,operation_key),
 CHECK ((status='completed') = (result IS NOT NULL)),
 CHECK (status<>'completed' OR phase='published')
);
