WITH messages AS (
    SELECT count(*) AS total_messages,
           count(*) FILTER (WHERE type='tool') AS tool_calls,
           count(*) FILTER (WHERE error IS NOT NULL AND error<>'') AS errors,
           COALESCE(sum(tokens),0) AS tokens
    FROM monitor_messages WHERE tenant_id=$1
), recent_responses AS (
    SELECT response_time FROM monitor_messages
    WHERE tenant_id=$1 AND response_time IS NOT NULL AND response_time<>0
    ORDER BY cursor DESC LIMIT 100
)
SELECT jsonb_build_object(
    'total_messages',total_messages,
    'tool_calls',tool_calls,
    'errors',errors,
    'tokens',tokens,
    'avg_response_time',(SELECT COALESCE(avg(response_time),0) FROM recent_responses),
    'active_agents',(SELECT count(*) FROM monitor_agents WHERE tenant_id=$1),
    'interventions',(SELECT count(*) FROM monitor_interventions WHERE tenant_id=$1)
) FROM messages
