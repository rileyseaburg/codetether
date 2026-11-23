SELECT jsonb_build_object(
 'total_sent',count(e.id),
 'total_failed',count(e.id) FILTER (WHERE e.status='failed'),
 'sent_last_24h',count(e.id) FILTER (WHERE e.created_at>NOW()-INTERVAL '24 hours'),
 'sent_last_7d',count(e.id) FILTER (WHERE e.created_at>NOW()-INTERVAL '7 days'),
 'sent_last_30d',count(e.id) FILTER (WHERE e.created_at>NOW()-INTERVAL '30 days'),
 'quota_usage_percent',CASE WHEN s.daily_limit>0
 THEN round(s.emails_sent_today::numeric/s.daily_limit*100,2) ELSE 0 END)
FROM tenant_email_settings s LEFT JOIN outbound_emails e
 ON e.tenant_id=s.tenant_id AND e.created_at>NOW()-$2::int*INTERVAL '1 day'
WHERE s.tenant_id=$1
GROUP BY s.tenant_id,s.daily_limit,s.emails_sent_today
