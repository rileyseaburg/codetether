WITH updated AS (
INSERT INTO tenant_email_settings(tenant_id,provider,api_key_encrypted,
 from_email,from_name,reply_to_domain,enabled,daily_limit)
VALUES ($1,$2,encode(pgp_sym_encrypt($3,
 NULLIF(current_setting('app.encryption_key',true),''),'cipher-algo=aes256'),'base64'),
 $4,$5,$6,$7::boolean,$8::int)
ON CONFLICT(tenant_id) DO UPDATE SET provider=EXCLUDED.provider,
 api_key_encrypted=EXCLUDED.api_key_encrypted,from_email=EXCLUDED.from_email,
 from_name=EXCLUDED.from_name,reply_to_domain=EXCLUDED.reply_to_domain,
 enabled=EXCLUDED.enabled,daily_limit=EXCLUDED.daily_limit,updated_at=NOW()
RETURNING tenant_id

) SELECT jsonb_build_object('tenant_id',tenant_id) FROM updated
