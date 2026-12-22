# Real access.allow gate: RBAC + tenant isolation + API-key scope enforcement.
# Uses policies/data.json without replacing policy decisions or permission data.
# Example: opa test policies/ -v
package boards_access_test

import rego.v1
import data.access

request(role, source, scopes, action, tenant) := {
    "user": {"user_id": "board-user", "roles": [role], "tenant_id": "t-1",
        "auth_source": source, "scopes": scopes},
    "action": action, "resource": {"type": "ticket", "tenant_id": tenant},
}

test_editor_same_tenant_claim_allowed if {
    access.allow with input as request("editor", "keycloak", [], "tickets:claim", "t-1")
}

test_editor_cross_tenant_claim_denied if {
    not access.allow with input as request("editor", "keycloak", [], "tickets:claim", "t-2")
}

test_agent_same_tenant_write_allowed if {
    access.allow with input as request("a2a-agent", "keycloak", [], "tickets:write", "t-1")
}

test_agent_cross_tenant_write_denied if {
    not access.allow with input as request("a2a-agent", "keycloak", [], "tickets:write", "t-2")
}

test_explicit_api_key_scope_claim_allowed if {
    scopes := ["tickets:read", "tickets:claim"]
    access.allow with input as request("editor", "api_key", scopes, "tickets:claim", "t-1")
}

test_explicit_api_key_scope_board_write_denied if {
    scopes := ["tickets:read", "tickets:claim"]
    context := request("editor", "api_key", scopes, "boards:write", "t-1")
    board := object.union(context, {"resource": {"type": "board", "tenant_id": "t-1"}})
    not access.allow with input as board
}

test_wildcard_api_key_ticket_write_and_claim_allowed if {
    every action in ["tickets:write", "tickets:claim"] {
        access.allow with input as request("editor", "api_key", ["tickets:*"], action, "t-1")
    }
}

test_default_api_key_scopes_claim_denied if {
    data.api_key_default_scopes == ["tasks:read", "tasks:write"]
    not access.allow with input as request("editor", "api_key", data.api_key_default_scopes, "tickets:claim", "t-1")
}