-- Forgejo issue, pull-request, branch and commit links with sync metadata.
-- Usage: SELECT * FROM ticket_forgejo_links WHERE ticket_id = $1;
CREATE TABLE ticket_forgejo_links (
    id UUID PRIMARY KEY DEFAULT gen_random_uuid(),
    tenant_id TEXT NOT NULL,
    ticket_id UUID NOT NULL REFERENCES tickets(id) ON DELETE CASCADE,
    repository TEXT NOT NULL,
    link_type TEXT NOT NULL CHECK (link_type IN ('issue', 'pull_request', 'branch', 'commit')),
    external_number BIGINT CHECK (external_number IS NULL OR external_number > 0),
    branch_name TEXT,
    head_sha TEXT,
    base_branch TEXT,
    external_url TEXT,
    remote_state TEXT NOT NULL DEFAULT 'open' CHECK (remote_state IN ('open', 'draft', 'closed', 'merged', 'deleted')),
    is_draft BOOLEAN NOT NULL DEFAULT false,
    mergeable BOOLEAN,
    ci_state TEXT NOT NULL DEFAULT 'unknown' CHECK (ci_state IN ('unknown', 'pending', 'success', 'failure', 'error')),
    ci_checks JSONB NOT NULL DEFAULT '[]'::jsonb,
    review_verdict TEXT NOT NULL DEFAULT 'pending'
        CHECK (review_verdict IN ('pending', 'approved', 'changes_requested', 'blocked')),
    merge_commit_sha TEXT,
    forgejo_delivery_key TEXT,
    forgejo_remote_task_id BIGINT,
    last_synced_at TIMESTAMPTZ NOT NULL DEFAULT NOW(),
    created_at TIMESTAMPTZ NOT NULL DEFAULT NOW(),
    updated_at TIMESTAMPTZ NOT NULL DEFAULT NOW()
);
CREATE UNIQUE INDEX idx_ticket_fg_unique_number ON ticket_forgejo_links
    (tenant_id, repository, link_type, external_number) WHERE external_number IS NOT NULL;
CREATE UNIQUE INDEX idx_ticket_fg_unique_branch ON ticket_forgejo_links
    (tenant_id, repository, branch_name) WHERE link_type = 'branch' AND branch_name IS NOT NULL;
CREATE INDEX idx_ticket_fg_ticket ON ticket_forgejo_links (tenant_id, ticket_id);
CREATE INDEX idx_ticket_fg_repo_pr ON ticket_forgejo_links (tenant_id, repository, external_number)
    WHERE link_type = 'pull_request';