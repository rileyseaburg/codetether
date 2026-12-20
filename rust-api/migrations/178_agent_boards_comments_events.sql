-- Ticket comments, append-only event records and board automation rules.
-- Usage: SELECT * FROM ticket_events WHERE board_id = $1 AND seq > $2 ORDER BY seq;
CREATE TABLE ticket_comments (
    id UUID PRIMARY KEY DEFAULT gen_random_uuid(),
    tenant_id TEXT NOT NULL,
    ticket_id UUID NOT NULL REFERENCES tickets(id) ON DELETE CASCADE,
    author_type TEXT NOT NULL CHECK (author_type IN ('human', 'agent', 'system', 'forgejo_webhook')),
    author_id TEXT NOT NULL,
    comment_kind TEXT NOT NULL DEFAULT 'comment'
        CHECK (comment_kind IN ('comment', 'handoff', 'review_summary', 'blocker', 'system')),
    body TEXT NOT NULL CHECK (length(body) BETWEEN 1 AND 65536),
    structured_payload JSONB NOT NULL DEFAULT '{}'::jsonb,
    forgejo_comment_id BIGINT,
    created_at TIMESTAMPTZ NOT NULL DEFAULT NOW(),
    updated_at TIMESTAMPTZ NOT NULL DEFAULT NOW()
);
CREATE UNIQUE INDEX idx_ticket_comments_fg_id ON ticket_comments (tenant_id, ticket_id, forgejo_comment_id)
    WHERE forgejo_comment_id IS NOT NULL;
CREATE INDEX idx_ticket_comments_ticket ON ticket_comments (tenant_id, ticket_id, created_at ASC);

CREATE TABLE ticket_events (
    seq BIGSERIAL PRIMARY KEY,
    tenant_id TEXT NOT NULL,
    board_id UUID NOT NULL REFERENCES boards(id) ON DELETE CASCADE,
    ticket_id UUID NOT NULL REFERENCES tickets(id) ON DELETE CASCADE,
    event_type TEXT NOT NULL,
    actor_type TEXT NOT NULL CHECK (actor_type IN ('human', 'agent', 'system', 'forgejo_webhook')),
    actor_id TEXT NOT NULL,
    claim_epoch BIGINT,
    dedupe_key TEXT,
    payload JSONB NOT NULL DEFAULT '{}'::jsonb,
    created_at TIMESTAMPTZ NOT NULL DEFAULT NOW()
);
CREATE UNIQUE INDEX idx_ticket_events_dedupe ON ticket_events (tenant_id, ticket_id, dedupe_key)
    WHERE dedupe_key IS NOT NULL;
CREATE INDEX idx_ticket_events_board_seq ON ticket_events (tenant_id, board_id, seq ASC);
CREATE INDEX idx_ticket_events_ticket_seq ON ticket_events (tenant_id, ticket_id, seq DESC);

CREATE TABLE board_automation_rules (
    id UUID PRIMARY KEY DEFAULT gen_random_uuid(),
    tenant_id TEXT NOT NULL,
    board_id UUID NOT NULL REFERENCES boards(id) ON DELETE CASCADE,
    name TEXT NOT NULL CHECK (length(trim(name)) BETWEEN 1 AND 128),
    enabled BOOLEAN NOT NULL DEFAULT true,
    trigger_event TEXT NOT NULL CHECK (trigger_event IN (
        'ticket.created', 'ticket.unblocked', 'ticket.handed_off', 'forgejo.issue_opened',
        'forgejo.pr_opened', 'forgejo.pr_ready_for_review', 'forgejo.ci_passed', 'forgejo.ci_failed',
        'forgejo.review_approved', 'forgejo.review_changes_requested', 'forgejo.pr_merged', 'forgejo.pr_closed')),
    conditions JSONB NOT NULL DEFAULT '{}'::jsonb,
    actions JSONB NOT NULL DEFAULT '[]'::jsonb,
    created_at TIMESTAMPTZ NOT NULL DEFAULT NOW(),
    updated_at TIMESTAMPTZ NOT NULL DEFAULT NOW()
);
CREATE INDEX idx_board_rules_board_trigger ON board_automation_rules (tenant_id, board_id, trigger_event)
    WHERE enabled = true;