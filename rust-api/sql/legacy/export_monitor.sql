-- Read-only legacy SQLite extraction: one complete message object per line.
-- Run with sqlite3 -readonly -batch -noheader ARCHIVE.db < this-file.sql.
-- Export to a new private file; never overwrite the database or its backup.
SELECT json_object(
    'id', id,
    'timestamp', timestamp,
    'type', type,
    'agent_name', agent_name,
    'content', content,
    'metadata', json(CASE WHEN metadata IS NULL OR metadata = '' THEN '{}' ELSE metadata END),
    'response_time', response_time,
    'tokens', tokens,
    'error', error
)
FROM messages
ORDER BY timestamp, id;
