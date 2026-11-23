-- All native operations before explicit plan support provisioned free tenants.
-- Preserve their replay identity after adding the plan to the durable intent.
UPDATE tenant_provisioning_operations
 SET intent = intent || jsonb_build_object('plan', 'free')
 WHERE NOT (intent ? 'plan');
