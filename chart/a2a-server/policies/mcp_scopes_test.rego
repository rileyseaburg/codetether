package mcp_scopes_test
import rego.v1
import data.access

context := {"user": {"user_id": "user", "roles": ["editor"], "tenant_id": "one", "auth_source": "keycloak", "scopes": ["mcp:read"]}, "action": "mcp:read", "resource": {"tenant_id": "one"}}

test_read_scope_does_not_grant_write if {
    access.allow with input as context
    not access.allow with input as object.union(context, {"action":"mcp:write"})
}

test_write_scope_requires_role_and_tenant if {
    user := object.union(context.user, {"scopes":["mcp:write"]})
    write := object.union(context, {"user":user, "action":"mcp:write"})
    access.allow with input as write
    not access.allow with input as object.union(write, {"user":object.union(user, {"roles":["viewer"]})})
    not access.allow with input as object.union(write, {"resource":{"tenant_id":"other"}})
}

test_admin_does_not_bypass_missing_scope if {
    user := object.union(context.user, {"roles":["admin"], "scopes":[]})
    not access.allow with input as object.union(context, {"user":user})
}

test_missing_malformed_and_wildcard_scopes_fail_closed if {
    every scopes in [null, "mcp:read", {"key":"mcp:read"}, ["mcp:*"], ["MCP:READ"], ["mcp:read", 42]] {
        user := object.union(context.user, {"scopes":scopes})
        not access.allow with input as object.union(context, {"user":user})
    }
    not access.allow with input as object.union(object.remove(context, ["user"]), {"user":object.remove(context.user, ["scopes"])})
}

test_non_oauth_and_non_mcp_permissions_keep_existing_gates if {
    every source in ["self-service", "spiffe"] {
        user := object.union(context.user, {"auth_source":source, "scopes":[]})
        access.allow with input as object.union(context, {"user":user})
    }
    user := object.union(context.user, {"scopes":[]})
    access.allow with input as object.union(context, {"user":user, "action":"tasks:read"})
    not access.allow with input as object.union(context, {"user":object.union(user,{"auth_source":"api_key"})})
}
