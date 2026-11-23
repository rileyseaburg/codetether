-- Only signed bodies enter this queue. Routing comes from operator configuration.
CREATE TABLE github_mention_inbox (
    tenant_id TEXT NOT NULL,
    installation_id BIGINT NOT NULL CHECK (installation_id > 0),
    repository TEXT NOT NULL,
    payload_digest TEXT NOT NULL CHECK (length(payload_digest) = 64),
    event_name TEXT NOT NULL,
    workspace_id TEXT NOT NULL,
    worker TEXT NOT NULL,
    model TEXT NOT NULL,
    context JSONB NOT NULL CHECK (jsonb_typeof(context) = 'object'),
    received_at TIMESTAMPTZ NOT NULL DEFAULT NOW(),
    consumed_at TIMESTAMPTZ,
    PRIMARY KEY (tenant_id, installation_id, repository, payload_digest)
);
CREATE INDEX github_mention_inbox_pending ON github_mention_inbox(received_at)
    WHERE consumed_at IS NULL;
