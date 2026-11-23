-- A process owner may clear only the startup generation it published.
-- NULL preserves existing rows until the native launcher takes ownership.
ALTER TABLE workspaces ADD COLUMN IF NOT EXISTS agent_generation UUID;
