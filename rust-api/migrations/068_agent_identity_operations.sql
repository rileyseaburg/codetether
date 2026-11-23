CREATE TABLE IF NOT EXISTS agent_identity_operations (
 provisioning_id TEXT PRIMARY KEY,
 actor_id TEXT NOT NULL,
 spiffe_id TEXT NOT NULL UNIQUE,
 request JSONB NOT NULL,
 status TEXT NOT NULL CHECK(status IN ('running','unknown','completed')),
 phase TEXT NOT NULL CHECK(phase IN ('admitted','workload','keycloak','bound','publishing','published')),
 state JSONB NOT NULL DEFAULT '{}',
 result JSONB,
 created_at TIMESTAMPTZ NOT NULL DEFAULT NOW(),
 updated_at TIMESTAMPTZ NOT NULL DEFAULT NOW(),
 CHECK(status <> 'completed' OR (phase='published' AND result IS NOT NULL))
);
