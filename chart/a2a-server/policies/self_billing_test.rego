package access_test
import rego.v1
import data.access
billing_input := {"action":"billing:write", "user":{"user_id":"u1","tenant_id":"t1","roles":["viewer"],"auth_source":"keycloak","scopes":[]},"resource":{"type":"user_billing","owner_id":"u1","tenant_id":"t1"},"provenance":{}}
test_self_billing_user if { access.allow with input as billing_input }
test_self_billing_foreign_owner_denied if { not access.allow with input as object.union(billing_input,{"resource":{"type":"user_billing","owner_id":"u2","tenant_id":"t1"}}) }
test_self_billing_foreign_tenant_denied if { not access.allow with input as object.union(billing_input,{"resource":{"type":"user_billing","owner_id":"u1","tenant_id":"t2"}}) }
test_self_billing_unscoped_key_denied if { not access.allow with input as object.union(billing_input,{"user":object.union(billing_input.user,{"auth_source":"api_key"})}) }
test_self_billing_scoped_key if { access.allow with input as object.union(billing_input,{"user":object.union(billing_input.user,{"auth_source":"api_key","scopes":["billing:write"]})}) }
test_self_billing_workload_denied if { not access.allow with input as object.union(billing_input,{"user":object.union(billing_input.user,{"auth_source":"spiffe"})}) }

test_self_billing_read if { access.allow with input as object.union(billing_input,{"action":"billing:read"}) }
test_self_billing_read_key_scopes if { not access.allow with input as object.union(billing_input,{"action":"billing:read","user":object.union(billing_input.user,{"auth_source":"api_key","scopes":["billing:write"]})}) }
