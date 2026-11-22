package access_test

import rego.v1
import data.access

context := {"user": {"user_id": "user", "roles": ["editor"], "tenant_id": "one", "auth_source": "api_key", "scopes": ["tasks:read"]}, "action": "tasks:read", "resource": {"tenant_id": "one"}, "provenance": {}}

test_matching_role_tenant_and_scope if {
    access.allow with input as context
}

test_cross_tenant_denied if {
    not access.allow with input as object.union(context, {"resource": {"tenant_id": "two"}})
}

test_missing_scope_denied if {
    not access.allow with input as object.union(context, {"action": "tasks:write"})
}

test_missing_role_denied if {
    user := object.union(context.user, {"roles": []})
    not access.allow with input as object.union(context, {"user": user})
}

test_empty_input_denied if {
    not access.allow with input as {}
}
