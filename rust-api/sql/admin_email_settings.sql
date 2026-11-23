SELECT jsonb_build_object(
 'tenant_id',tenant_id,'provider',provider,'from_email',from_email,
 'from_name',from_name,'reply_to_domain',reply_to_domain,'enabled',enabled,
 'daily_limit',daily_limit,'emails_sent_today',emails_sent_today,
 'last_reset_date',last_reset_date,'created_at',created_at,'updated_at',updated_at)
FROM tenant_email_settings WHERE tenant_id=$1
