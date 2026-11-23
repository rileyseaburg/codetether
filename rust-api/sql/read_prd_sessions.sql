WITH selected AS (
 SELECT p.id, p.workspace_id AS codebase_id, p.session_id, p.title,
        p.created_at, p.updated_at,
        (SELECT count(*) FROM session_messages m WHERE m.session_id=s.id) AS message_count
 FROM prd_chat_sessions p
 JOIN sessions s ON s.id=p.session_id AND s.workspace_id=p.workspace_id
 WHERE p.workspace_id=$1 AND (s.tenant_id=$2 OR s.tenant_id IS NULL)
 ORDER BY p.updated_at DESC NULLS LAST,p.id DESC
 LIMIT $3::int
), encoded AS (
 SELECT to_jsonb(selected) AS item,updated_at,id FROM selected
)
SELECT CASE WHEN sum(octet_length(item::text)) OVER ()>900000
 THEN jsonb_build_object('oversized',true) ELSE item END
FROM encoded ORDER BY updated_at DESC NULLS LAST,id DESC
