-- Stable conversation association; legacy links remain readable without a key.
ALTER TABLE prd_chat_sessions ADD COLUMN IF NOT EXISTS conversation_id TEXT;
CREATE UNIQUE INDEX IF NOT EXISTS idx_prd_conversation_identity
ON prd_chat_sessions(workspace_id,conversation_id) WHERE conversation_id IS NOT NULL;
