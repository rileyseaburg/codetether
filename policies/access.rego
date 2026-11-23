# Combined entrypoint for the native control plane. Evaluate all three policy
# gates against the same input and policy snapshot in one OPA request.
package access

import rego.v1
import data.authz
import data.tenants
import data.api_keys

default allow := false

allow if {
    authz.allow
    tenants.allow
    api_keys.allow
    mcp_oauth_scope_permits
}

# OAuth scopes constrain Keycloak MCP grants in addition to role/tenant checks.
# API keys and first-party/workload credentials retain their existing gates.
mcp_oauth_scope_required if {
    input.user.auth_source == "keycloak"
    input.action in {"mcp:read", "mcp:write"}
}

mcp_oauth_scope_permits if {
    not mcp_oauth_scope_required
}

mcp_oauth_scope_permits if {
    mcp_oauth_scope_required
    is_array(input.user.scopes)
    every scope in input.user.scopes { is_string(scope) }
    input.action in input.user.scopes
}
