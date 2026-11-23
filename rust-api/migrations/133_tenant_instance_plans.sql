CREATE TABLE tenant_instance_plans (
 cluster_key TEXT NOT NULL,
 tenant_id TEXT NOT NULL REFERENCES tenants(id),
 intent JSONB NOT NULL,
 created_at TIMESTAMPTZ NOT NULL DEFAULT clock_timestamp(),
 PRIMARY KEY (cluster_key, tenant_id)
);
