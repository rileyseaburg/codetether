package user_api_keys_test

import rego.v1
import data.access

user := {"user_id":"owner", "tenant_id":"tenant", "roles":[], "scopes":[], "auth_source":"keycloak"}
resource := {"type":"user_api_keys", "owner_id":"owner", "tenant_id":"tenant"}

test_owner_can_manage_keys if {
    every action in ["api_keys:read", "api_keys:write", "api_keys:delete"] {
        access.allow with input as {"user":user,"action":action,"resource":resource}
    }
}

test_foreign_owner_denied if {
    foreign := object.union(resource, {"owner_id":"other"})
    not access.allow with input as {"user":user,"action":"api_keys:read","resource":foreign}
}

test_key_requires_scope if {
    key := object.union(user, {"auth_source":"api_key"})
    not access.allow with input as {"user":key,"action":"api_keys:read","resource":resource}
    scoped := object.union(key, {"scopes":["api_keys:read"]})
    access.allow with input as {"user":scoped,"action":"api_keys:read","resource":resource}
}
