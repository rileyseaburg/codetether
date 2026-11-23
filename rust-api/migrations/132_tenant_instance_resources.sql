CREATE TABLE tenant_instance_resources (
 cluster_key TEXT NOT NULL,
 resource_path TEXT NOT NULL,
 tenant_id TEXT NOT NULL REFERENCES tenants(id),
 intent JSONB NOT NULL,
 phase TEXT NOT NULL CHECK (phase IN ('started','confirmed')),
 resource_uid TEXT,
 resource_version TEXT,
 updated_at TIMESTAMPTZ NOT NULL DEFAULT clock_timestamp(),
 PRIMARY KEY (cluster_key, resource_path),
 CHECK ((phase = 'started' AND resource_uid IS NULL AND resource_version IS NULL)
     OR (phase = 'confirmed' AND resource_uid IS NOT NULL AND resource_version IS NOT NULL))
);
CREATE INDEX tenant_instance_resources_tenant ON tenant_instance_resources(tenant_id);
