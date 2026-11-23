package user_profile_test
import rego.v1
import data.access

context := {"user":{"user_id":"u","tenant_id":"t","auth_source":"keycloak","roles":["viewer"],"scopes":[]},"action":"users:profile","resource":{"type":"user_profile","owner_id":"u","tenant_id":"t"}}

test_own_profile if { access.allow with input as context }
test_foreign_owner_denied if {
    not access.allow with input as object.union(context, {"resource":{"type":"user_profile","owner_id":"other","tenant_id":"t"}})
}
test_foreign_tenant_denied if {
    not access.allow with input as object.union(context, {"resource":{"type":"user_profile","owner_id":"u","tenant_id":"other"}})
}
test_api_key_requires_scope if {
    user := object.union(context.user, {"auth_source":"api_key"})
    not access.allow with input as object.union(context, {"user":user})
}
test_api_key_profile_scope if {
    user := object.union(context.user, {"auth_source":"api_key","scopes":["users:profile"]})
    access.allow with input as object.union(context, {"user":user})
}
test_workload_cannot_read_human_profile if {
    user := object.union(context.user, {"auth_source":"spiffe"})
    not access.allow with input as object.union(context, {"user":user})
}
