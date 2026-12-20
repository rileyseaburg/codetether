-- Tickets with hierarchy, dispatch claims, leases and optimistic versions.
-- Usage: SELECT * FROM tickets WHERE board_id = $1 ORDER BY priority, rank, created_at;
CREATE TABLE tickets (
    id UUID PRIMARY KEY DEFAULT gen_random_uuid(),
    tenant_id TEXT NOT NULL,
    board_id UUID NOT NULL REFERENCES boards(id) ON DELETE CASCADE,
    column_id UUID NOT NULL REFERENCES board_columns(id) ON DELETE RESTRICT,
    workspace_id TEXT REFERENCES workspaces(id) ON DELETE SET NULL,
    ticket_number BIGINT NOT NULL CHECK (ticket_number > 0),
    ticket_key TEXT NOT NULL,
    parent_ticket_id UUID REFERENCES tickets(id) ON DELETE SET NULL,
    root_ticket_id UUID REFERENCES tickets(id) ON DELETE SET NULL,
    spawn_depth INTEGER NOT NULL DEFAULT 0 CHECK (spawn_depth >= 0 AND spawn_depth <= 16),
    ticket_type TEXT NOT NULL DEFAULT 'task' CHECK (ticket_type IN ('epic', 'story', 'task', 'bug', 'chore', 'review')),
    title TEXT NOT NULL CHECK (length(trim(title)) BETWEEN 1 AND 300),
    description TEXT NOT NULL DEFAULT '',
    acceptance_criteria JSONB NOT NULL DEFAULT '[]'::jsonb,
    external_context JSONB NOT NULL DEFAULT '{}'::jsonb,
    priority INTEGER NOT NULL DEFAULT 2 CHECK (priority BETWEEN 0 AND 4),
    rank DOUBLE PRECISION NOT NULL DEFAULT 1000.0,
    labels TEXT[] NOT NULL DEFAULT '{}',
    custom_fields JSONB NOT NULL DEFAULT '{}'::jsonb,
    target_agent_name TEXT,
    target_worker_id TEXT,
    worker_personality TEXT,
    required_capabilities JSONB NOT NULL DEFAULT '[]'::jsonb,
    model_ref TEXT,
    preferred_session_id TEXT,
    assignee_type TEXT CHECK (assignee_type IN ('human', 'agent')),
    assignee_id TEXT,
    claimed_by_worker_id TEXT,
    claimed_by_agent_id TEXT,
    claim_role TEXT CHECK (claim_role IN ('triage', 'prepare', 'implement', 'review', 'fix', 'remediate', 'verify')),
    claim_epoch BIGINT NOT NULL DEFAULT 0 CHECK (claim_epoch >= 0),
    claim_attempts INTEGER NOT NULL DEFAULT 0 CHECK (claim_attempts >= 0),
    claim_lease_expires_at TIMESTAMPTZ,
    active_task_id TEXT REFERENCES tasks(id) ON DELETE SET NULL,
    blocked_reason TEXT,
    due_at TIMESTAMPTZ,
    started_at TIMESTAMPTZ,
    completed_at TIMESTAMPTZ,
    idempotency_key TEXT,
    created_by_type TEXT NOT NULL CHECK (created_by_type IN ('human', 'agent', 'system', 'forgejo_webhook')),
    created_by_id TEXT NOT NULL,
    provenance JSONB NOT NULL DEFAULT '{}'::jsonb,
    version BIGINT NOT NULL DEFAULT 1 CHECK (version > 0),
    created_at TIMESTAMPTZ NOT NULL DEFAULT NOW(),
    updated_at TIMESTAMPTZ NOT NULL DEFAULT NOW(),
    UNIQUE (board_id, ticket_number),
    UNIQUE (tenant_id, ticket_key)
);
CREATE UNIQUE INDEX idx_tickets_idempotency ON tickets (tenant_id, board_id, idempotency_key)
    WHERE idempotency_key IS NOT NULL;
CREATE INDEX idx_tickets_board_col_rank ON tickets
    (tenant_id, board_id, column_id, priority ASC, rank ASC, created_at ASC);
CREATE INDEX idx_tickets_claim_ready ON tickets
    (tenant_id, board_id, target_agent_name, priority ASC, created_at ASC)
    WHERE claimed_by_worker_id IS NULL;
CREATE INDEX idx_tickets_lease_expiry ON tickets (claim_lease_expires_at)
    WHERE claim_lease_expires_at IS NOT NULL;
CREATE INDEX idx_tickets_parent ON tickets (parent_ticket_id) WHERE parent_ticket_id IS NOT NULL;
CREATE INDEX idx_tickets_labels_gin ON tickets USING GIN (labels);
CREATE INDEX idx_tickets_capabilities_gin ON tickets USING GIN (required_capabilities);