-- Directed ticket dependencies and execution task links.
-- Usage: SELECT * FROM ticket_task_links WHERE ticket_id = $1 ORDER BY created_at DESC;
CREATE TABLE ticket_dependencies (
    tenant_id TEXT NOT NULL,
    source_ticket_id UUID NOT NULL REFERENCES tickets(id) ON DELETE CASCADE,
    target_ticket_id UUID NOT NULL REFERENCES tickets(id) ON DELETE CASCADE,
    relation_type TEXT NOT NULL CHECK (relation_type IN ('blocks', 'relates_to', 'duplicates')),
    created_by_type TEXT NOT NULL CHECK (created_by_type IN ('human', 'agent', 'system')),
    created_by_id TEXT NOT NULL,
    created_at TIMESTAMPTZ NOT NULL DEFAULT NOW(),
    PRIMARY KEY (source_ticket_id, target_ticket_id, relation_type),
    CHECK (source_ticket_id <> target_ticket_id)
);
CREATE INDEX idx_ticket_deps_target ON ticket_dependencies (tenant_id, target_ticket_id, relation_type);

CREATE TABLE ticket_task_links (
    id UUID PRIMARY KEY DEFAULT gen_random_uuid(),
    tenant_id TEXT NOT NULL,
    ticket_id UUID NOT NULL REFERENCES tickets(id) ON DELETE CASCADE,
    task_id TEXT NOT NULL REFERENCES tasks(id) ON DELETE CASCADE,
    run_id TEXT,
    claim_epoch BIGINT NOT NULL DEFAULT 0,
    role TEXT NOT NULL CHECK (role IN ('triage', 'prepare', 'implement', 'review', 'fix', 'remediate', 'verify')),
    agent_id TEXT,
    worker_id TEXT,
    status TEXT NOT NULL DEFAULT 'queued',
    summary TEXT,
    created_at TIMESTAMPTZ NOT NULL DEFAULT NOW(),
    completed_at TIMESTAMPTZ,
    UNIQUE (ticket_id, task_id)
);
CREATE INDEX idx_ticket_task_links_ticket ON ticket_task_links (tenant_id, ticket_id, created_at DESC);
CREATE INDEX idx_ticket_task_links_task ON ticket_task_links (task_id);