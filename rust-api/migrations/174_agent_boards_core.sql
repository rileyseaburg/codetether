-- Boards and ordered workflow columns; tenant RLS is installed in migration 179.
-- Usage: SELECT * FROM board_columns WHERE board_id = $1 ORDER BY position;
CREATE TABLE boards (
    id UUID PRIMARY KEY DEFAULT gen_random_uuid(),
    tenant_id TEXT NOT NULL,
    workspace_id TEXT REFERENCES workspaces(id) ON DELETE SET NULL,
    key TEXT NOT NULL CHECK (key ~ '^[A-Z][A-Z0-9]{1,15}$'),
    name TEXT NOT NULL CHECK (length(trim(name)) BETWEEN 1 AND 128),
    description TEXT NOT NULL DEFAULT '',
    ticket_seq BIGINT NOT NULL DEFAULT 0 CHECK (ticket_seq >= 0),
    default_forgejo_repo TEXT,
    forgejo_issue_sync_mode TEXT NOT NULL DEFAULT 'link_only'
        CHECK (forgejo_issue_sync_mode IN ('none', 'link_only', 'mirror_outbound', 'bidirectional')),
    auto_dispatch_ready BOOLEAN NOT NULL DEFAULT false,
    auto_merge_on_gate_pass BOOLEAN NOT NULL DEFAULT false,
    max_spawn_depth INTEGER NOT NULL DEFAULT 4 CHECK (max_spawn_depth BETWEEN 1 AND 16),
    max_children_per_ticket INTEGER NOT NULL DEFAULT 25 CHECK (max_children_per_ticket BETWEEN 1 AND 200),
    default_lease_seconds INTEGER NOT NULL DEFAULT 600 CHECK (default_lease_seconds BETWEEN 60 AND 86400),
    max_claim_attempts INTEGER NOT NULL DEFAULT 5 CHECK (max_claim_attempts BETWEEN 1 AND 50),
    okr_id UUID REFERENCES okrs(id) ON DELETE SET NULL,
    settings JSONB NOT NULL DEFAULT '{}'::jsonb,
    archived_at TIMESTAMPTZ,
    created_by_type TEXT NOT NULL DEFAULT 'human' CHECK (created_by_type IN ('human', 'agent', 'system')),
    created_by_id TEXT NOT NULL,
    created_at TIMESTAMPTZ NOT NULL DEFAULT NOW(),
    updated_at TIMESTAMPTZ NOT NULL DEFAULT NOW(),
    UNIQUE (tenant_id, key)
);
CREATE INDEX idx_boards_tenant ON boards (tenant_id) WHERE archived_at IS NULL;
CREATE INDEX idx_boards_workspace ON boards (tenant_id, workspace_id);
CREATE INDEX idx_boards_forgejo_repo ON boards (tenant_id, default_forgejo_repo)
    WHERE default_forgejo_repo IS NOT NULL;

CREATE TABLE board_columns (
    id UUID PRIMARY KEY DEFAULT gen_random_uuid(),
    board_id UUID NOT NULL REFERENCES boards(id) ON DELETE CASCADE,
    tenant_id TEXT NOT NULL,
    slug TEXT NOT NULL CHECK (slug ~ '^[a-z0-9][a-z0-9_-]{0,63}$'),
    name TEXT NOT NULL CHECK (length(trim(name)) BETWEEN 1 AND 64),
    category TEXT NOT NULL CHECK (category IN
        ('backlog', 'ready', 'in_progress', 'in_review', 'changes_requested', 'blocked', 'done', 'cancelled')),
    position INTEGER NOT NULL CHECK (position >= 0),
    wip_limit INTEGER CHECK (wip_limit IS NULL OR wip_limit > 0),
    is_default_entry BOOLEAN NOT NULL DEFAULT false,
    created_at TIMESTAMPTZ NOT NULL DEFAULT NOW(),
    updated_at TIMESTAMPTZ NOT NULL DEFAULT NOW(),
    UNIQUE (board_id, slug),
    UNIQUE (board_id, position)
);
CREATE INDEX idx_board_columns_board ON board_columns (board_id, position);