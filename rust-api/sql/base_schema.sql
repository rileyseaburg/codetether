-- Base schema captured from a2a_server.database._init_schema.
-- Rename operations explicitly test legacy column presence; other failures stop startup.

CREATE TABLE IF NOT EXISTS tenants (
    id TEXT PRIMARY KEY,
    realm_name TEXT UNIQUE NOT NULL,
    display_name TEXT,
    plan TEXT DEFAULT 'free',
    stripe_customer_id TEXT,
    stripe_subscription_id TEXT,
    created_at TIMESTAMPTZ DEFAULT NOW(),
    updated_at TIMESTAMPTZ DEFAULT NOW()
);

CREATE TABLE IF NOT EXISTS workers (
    worker_id TEXT PRIMARY KEY,
    name TEXT NOT NULL,
    capabilities JSONB DEFAULT '[]'::jsonb,
    hostname TEXT,
    models JSONB DEFAULT '[]'::jsonb,
    global_workspace_id TEXT,
    registered_at TIMESTAMPTZ DEFAULT NOW(),
    last_seen TIMESTAMPTZ DEFAULT NOW(),
    status TEXT DEFAULT 'active',
    tenant_id TEXT REFERENCES tenants(id)
);

ALTER TABLE workers ADD COLUMN IF NOT EXISTS models JSONB DEFAULT '[]'::jsonb;

ALTER TABLE workers ADD COLUMN IF NOT EXISTS global_workspace_id TEXT;

ALTER TABLE workers ADD COLUMN IF NOT EXISTS tenant_id TEXT REFERENCES tenants(id);

CREATE TABLE IF NOT EXISTS workspaces (
    id TEXT PRIMARY KEY,
    name TEXT NOT NULL,
    path TEXT NOT NULL,
    description TEXT DEFAULT '',
    worker_id TEXT REFERENCES workers(worker_id) ON DELETE SET NULL,
    agent_config JSONB DEFAULT '{}'::jsonb,
    created_at TIMESTAMPTZ DEFAULT NOW(),
    updated_at TIMESTAMPTZ DEFAULT NOW(),
    status TEXT DEFAULT 'active',
    session_id TEXT,
    agent_port INTEGER,
    tenant_id TEXT REFERENCES tenants(id),
    minio_path TEXT,
    last_sync_at TIMESTAMPTZ
);

ALTER TABLE workspaces ADD COLUMN IF NOT EXISTS tenant_id TEXT REFERENCES tenants(id);

ALTER TABLE workspaces ADD COLUMN IF NOT EXISTS minio_path TEXT;

ALTER TABLE workspaces ADD COLUMN IF NOT EXISTS last_sync_at TIMESTAMPTZ;

ALTER TABLE workspaces ADD COLUMN IF NOT EXISTS git_url TEXT;

ALTER TABLE workspaces ADD COLUMN IF NOT EXISTS git_branch TEXT DEFAULT 'main';

CREATE TABLE IF NOT EXISTS tasks (
    id TEXT PRIMARY KEY,
    workspace_id TEXT REFERENCES workspaces(id) ON DELETE CASCADE,
    title TEXT NOT NULL,
    prompt TEXT NOT NULL,
    agent_type TEXT DEFAULT 'build',
    status TEXT DEFAULT 'pending',
    priority INTEGER DEFAULT 0,
    worker_id TEXT REFERENCES workers(worker_id) ON DELETE SET NULL,
    result TEXT,
    error TEXT,
    metadata JSONB DEFAULT '{}'::jsonb,
    created_at TIMESTAMPTZ DEFAULT NOW(),
    updated_at TIMESTAMPTZ DEFAULT NOW(),
    started_at TIMESTAMPTZ,
    completed_at TIMESTAMPTZ,
    tenant_id TEXT REFERENCES tenants(id)
);

ALTER TABLE tasks ADD COLUMN IF NOT EXISTS tenant_id TEXT REFERENCES tenants(id);

ALTER TABLE tasks ADD COLUMN IF NOT EXISTS model TEXT;

DO $codetether_schema$
BEGIN
    IF EXISTS (SELECT 1 FROM pg_attribute
               WHERE attrelid = to_regclass('tasks')
                 AND attname = 'codebase_id' AND NOT attisdropped) THEN
        ALTER TABLE tasks RENAME COLUMN codebase_id TO workspace_id;
    END IF;
END
$codetether_schema$;

DO $codetether_schema$
BEGIN
    IF EXISTS (SELECT 1 FROM pg_attribute
               WHERE attrelid = to_regclass('sessions')
                 AND attname = 'codebase_id' AND NOT attisdropped) THEN
        ALTER TABLE sessions RENAME COLUMN codebase_id TO workspace_id;
    END IF;
END
$codetether_schema$;

DO $codetether_schema$
BEGIN
    IF EXISTS (SELECT 1 FROM pg_attribute
               WHERE attrelid = to_regclass('inbound_emails')
                 AND attname = 'codebase_id' AND NOT attisdropped) THEN
        ALTER TABLE inbound_emails RENAME COLUMN codebase_id TO workspace_id;
    END IF;
END
$codetether_schema$;

DO $codetether_schema$
BEGIN
    IF EXISTS (SELECT 1 FROM pg_attribute
               WHERE attrelid = to_regclass('outbound_emails')
                 AND attname = 'codebase_id' AND NOT attisdropped) THEN
        ALTER TABLE outbound_emails RENAME COLUMN codebase_id TO workspace_id;
    END IF;
END
$codetether_schema$;

DO $codetether_schema$
BEGIN
    IF EXISTS (SELECT 1 FROM pg_attribute
               WHERE attrelid = to_regclass('ralph_runs')
                 AND attname = 'codebase_id' AND NOT attisdropped) THEN
        ALTER TABLE ralph_runs RENAME COLUMN codebase_id TO workspace_id;
    END IF;
END
$codetether_schema$;

DO $codetether_schema$
BEGIN
    IF EXISTS (SELECT 1 FROM pg_attribute
               WHERE attrelid = to_regclass('prd_chat_sessions')
                 AND attname = 'codebase_id' AND NOT attisdropped) THEN
        ALTER TABLE prd_chat_sessions RENAME COLUMN codebase_id TO workspace_id;
    END IF;
END
$codetether_schema$;

DO $codetether_schema$
BEGIN
    IF EXISTS (SELECT 1 FROM pg_attribute
               WHERE attrelid = to_regclass('perpetual_loops')
                 AND attname = 'codebase_id' AND NOT attisdropped) THEN
        ALTER TABLE perpetual_loops RENAME COLUMN codebase_id TO workspace_id;
    END IF;
END
$codetether_schema$;

DO $codetether_schema$
BEGIN
    IF EXISTS (SELECT 1 FROM pg_attribute
               WHERE attrelid = to_regclass('workspaces')
                 AND attname = 'opencode_port' AND NOT attisdropped) THEN
        ALTER TABLE workspaces RENAME COLUMN opencode_port TO agent_port;
    END IF;
END
$codetether_schema$;

CREATE TABLE IF NOT EXISTS sessions (
    id TEXT PRIMARY KEY,
    workspace_id TEXT REFERENCES workspaces(id) ON DELETE CASCADE,
    project_id TEXT,
    directory TEXT,
    title TEXT,
    version TEXT,
    summary JSONB DEFAULT '{}'::jsonb,
    created_at TIMESTAMPTZ DEFAULT NOW(),
    updated_at TIMESTAMPTZ DEFAULT NOW(),
    tenant_id TEXT REFERENCES tenants(id),
    knative_service_name TEXT,
    worker_status TEXT DEFAULT 'pending',
    last_activity_at TIMESTAMPTZ
);

ALTER TABLE sessions ADD COLUMN IF NOT EXISTS tenant_id TEXT REFERENCES tenants(id);

ALTER TABLE sessions ADD COLUMN IF NOT EXISTS knative_service_name TEXT;

ALTER TABLE sessions ADD COLUMN IF NOT EXISTS worker_status TEXT DEFAULT 'pending';

ALTER TABLE sessions ADD COLUMN IF NOT EXISTS last_activity_at TIMESTAMPTZ;

CREATE TABLE IF NOT EXISTS session_messages (
    id TEXT PRIMARY KEY,
    session_id TEXT REFERENCES sessions(id) ON DELETE CASCADE,
    role TEXT,
    content TEXT,
    model TEXT,
    cost REAL,
    tokens JSONB DEFAULT '{}'::jsonb,
    tool_calls JSONB DEFAULT '[]'::jsonb,
    created_at TIMESTAMPTZ DEFAULT NOW()
);

CREATE TABLE IF NOT EXISTS monitor_messages (
    id TEXT PRIMARY KEY,
    timestamp TIMESTAMPTZ DEFAULT NOW(),
    type TEXT NOT NULL,
    agent_name TEXT NOT NULL,
    content TEXT NOT NULL,
    metadata JSONB DEFAULT '{}'::jsonb,
    response_time REAL,
    tokens INTEGER,
    error TEXT
);

CREATE TABLE IF NOT EXISTS inbound_emails (
    id TEXT PRIMARY KEY,
    from_email TEXT NOT NULL,
    to_email TEXT NOT NULL,
    subject TEXT,
    body_text TEXT,
    body_html TEXT,
    session_id TEXT,
    workspace_id TEXT,
    task_id TEXT,
    sender_ip TEXT,
    spf_result TEXT,
    status TEXT DEFAULT 'received',
    error TEXT,
    metadata JSONB DEFAULT '{}'::jsonb,
    received_at TIMESTAMPTZ DEFAULT NOW(),
    processed_at TIMESTAMPTZ,
    tenant_id TEXT REFERENCES tenants(id)
);

CREATE TABLE IF NOT EXISTS outbound_emails (
    id TEXT PRIMARY KEY,
    to_email TEXT NOT NULL,
    from_email TEXT NOT NULL,
    reply_to TEXT,
    subject TEXT NOT NULL,
    body_html TEXT,
    body_text TEXT,
    task_id TEXT,
    session_id TEXT,
    workspace_id TEXT,
    worker_id TEXT,
    status TEXT DEFAULT 'queued',
    sendgrid_message_id TEXT,
    error TEXT,
    metadata JSONB DEFAULT '{}'::jsonb,
    created_at TIMESTAMPTZ DEFAULT NOW(),
    sent_at TIMESTAMPTZ,
    tenant_id TEXT REFERENCES tenants(id)
);

CREATE TABLE IF NOT EXISTS ralph_runs (
    id TEXT PRIMARY KEY,
    prd JSONB NOT NULL,
    workspace_id TEXT,
    model TEXT,
    status TEXT DEFAULT 'pending',
    max_iterations INTEGER DEFAULT 10,
    current_iteration INTEGER DEFAULT 0,
    run_mode TEXT DEFAULT 'sequential',
    max_parallel INTEGER DEFAULT 3,
    story_results JSONB DEFAULT '[]'::jsonb,
    logs JSONB DEFAULT '[]'::jsonb,
    error TEXT,
    created_at TIMESTAMPTZ DEFAULT NOW(),
    started_at TIMESTAMPTZ,
    completed_at TIMESTAMPTZ,
    tenant_id TEXT REFERENCES tenants(id)
);

CREATE TABLE IF NOT EXISTS cronjobs (
    id UUID PRIMARY KEY DEFAULT gen_random_uuid(),
    tenant_id TEXT REFERENCES tenants(id),
    user_id TEXT,
    name TEXT NOT NULL,
    description TEXT,
    cron_expression TEXT NOT NULL,
    task_template JSONB DEFAULT '{}'::jsonb,
    timezone TEXT DEFAULT 'UTC',
    enabled BOOLEAN DEFAULT true,
    run_count INTEGER DEFAULT 0,
    last_run_at TIMESTAMPTZ,
    next_run_at TIMESTAMPTZ,
    created_at TIMESTAMPTZ DEFAULT NOW(),
    updated_at TIMESTAMPTZ DEFAULT NOW()
);

CREATE TABLE IF NOT EXISTS cronjob_runs (
    id TEXT PRIMARY KEY,
    cronjob_id UUID REFERENCES cronjobs(id) ON DELETE CASCADE,
    tenant_id TEXT REFERENCES tenants(id),
    status TEXT DEFAULT 'pending',
    task_id TEXT,
    error TEXT,
    duration_ms DOUBLE PRECISION,
    started_at TIMESTAMPTZ DEFAULT NOW(),
    completed_at TIMESTAMPTZ
);

CREATE INDEX IF NOT EXISTS idx_workers_status ON workers(status);

CREATE INDEX IF NOT EXISTS idx_workers_last_seen ON workers(last_seen);

CREATE INDEX IF NOT EXISTS idx_workspaces_worker ON workspaces(worker_id);

CREATE INDEX IF NOT EXISTS idx_workspaces_status ON workspaces(status);

CREATE INDEX IF NOT EXISTS idx_workspaces_path ON workspaces(path);

CREATE INDEX IF NOT EXISTS idx_tasks_status ON tasks(status);

CREATE INDEX IF NOT EXISTS idx_tasks_workspace ON tasks(workspace_id);

CREATE INDEX IF NOT EXISTS idx_tasks_worker ON tasks(worker_id);

CREATE INDEX IF NOT EXISTS idx_tasks_priority ON tasks(priority DESC, created_at ASC);

CREATE INDEX IF NOT EXISTS idx_sessions_workspace ON sessions(workspace_id);

CREATE INDEX IF NOT EXISTS idx_messages_session ON session_messages(session_id);

CREATE INDEX IF NOT EXISTS idx_cronjobs_tenant ON cronjobs(tenant_id);

CREATE INDEX IF NOT EXISTS idx_cronjobs_next_run ON cronjobs(next_run_at) WHERE enabled = true;

CREATE INDEX IF NOT EXISTS idx_cronjob_runs_job ON cronjob_runs(cronjob_id);

CREATE INDEX IF NOT EXISTS idx_tenants_realm ON tenants(realm_name);

CREATE INDEX IF NOT EXISTS idx_workers_tenant ON workers(tenant_id);

CREATE INDEX IF NOT EXISTS idx_workspaces_tenant ON workspaces(tenant_id);

CREATE INDEX IF NOT EXISTS idx_tasks_tenant ON tasks(tenant_id);

CREATE INDEX IF NOT EXISTS idx_sessions_tenant ON sessions(tenant_id);

CREATE INDEX IF NOT EXISTS idx_inbound_emails_session ON inbound_emails(session_id);

CREATE INDEX IF NOT EXISTS idx_inbound_emails_from ON inbound_emails(from_email);

CREATE INDEX IF NOT EXISTS idx_inbound_emails_received ON inbound_emails(received_at DESC);

CREATE INDEX IF NOT EXISTS idx_inbound_emails_status ON inbound_emails(status);

CREATE INDEX IF NOT EXISTS idx_outbound_emails_task ON outbound_emails(task_id);

CREATE INDEX IF NOT EXISTS idx_outbound_emails_session ON outbound_emails(session_id);

CREATE INDEX IF NOT EXISTS idx_outbound_emails_to ON outbound_emails(to_email);

CREATE INDEX IF NOT EXISTS idx_outbound_emails_created ON outbound_emails(created_at DESC);

CREATE INDEX IF NOT EXISTS idx_outbound_emails_status ON outbound_emails(status);

CREATE INDEX IF NOT EXISTS idx_ralph_runs_status ON ralph_runs(status);

CREATE INDEX IF NOT EXISTS idx_ralph_runs_created ON ralph_runs(created_at DESC);

CREATE INDEX IF NOT EXISTS idx_ralph_runs_workspace ON ralph_runs(workspace_id);

CREATE INDEX IF NOT EXISTS idx_ralph_runs_tenant ON ralph_runs(tenant_id);

CREATE TABLE IF NOT EXISTS agent_definitions (
    id TEXT PRIMARY KEY,
    name TEXT NOT NULL,
    description TEXT,
    mode TEXT DEFAULT 'primary',
    native BOOLEAN DEFAULT FALSE,
    hidden BOOLEAN DEFAULT FALSE,
    model TEXT,
    temperature REAL,
    top_p REAL,
    max_steps INTEGER,
    system_prompt TEXT,
    worker_id TEXT REFERENCES workers(worker_id) ON DELETE CASCADE,
    tenant_id TEXT REFERENCES tenants(id),
    created_at TIMESTAMPTZ DEFAULT NOW(),
    updated_at TIMESTAMPTZ DEFAULT NOW(),
    UNIQUE(worker_id, name)
);

CREATE INDEX IF NOT EXISTS idx_agent_definitions_worker ON agent_definitions(worker_id);

CREATE INDEX IF NOT EXISTS idx_agent_definitions_tenant ON agent_definitions(tenant_id);

-- Tracking table from database.db_run_migrations.
CREATE TABLE IF NOT EXISTS schema_migrations (
    id SERIAL PRIMARY KEY,
    migration_name TEXT NOT NULL UNIQUE,
    applied_at TIMESTAMPTZ DEFAULT NOW(),
    checksum TEXT
);
