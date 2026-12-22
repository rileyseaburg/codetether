# Board/ticket RBAC matrix and inherited roles against real policies/data.json.
# Example: opa test policies/ -v
package boards_authz_test

import rego.v1
import data.authz

permissions := {"boards:read", "boards:write", "boards:delete", "tickets:read", "tickets:write", "tickets:claim", "tickets:delete"}

role_matches(role, allowed) if {
    every action in permissions {
        expected := action in allowed
        actual := authz.allow with input as {
            "user": {"roles": [role], "auth_source": "keycloak"},
            "action": action, "resource": {},
        }
        actual == expected
    }
}

test_admin_all_board_ticket_permissions if {
    role_matches("admin", permissions)
}

test_operator_all_board_ticket_permissions if {
    role_matches("operator", permissions)
}

test_editor_all_except_board_delete if {
    role_matches("editor", permissions - {"boards:delete"})
}

test_viewer_read_only if {
    role_matches("viewer", {"boards:read", "tickets:read"})
}

test_agent_ticket_work_without_board_mutation_or_delete if {
    role_matches("a2a-agent", {"boards:read", "tickets:read", "tickets:write", "tickets:claim"})
}

test_inherited_roles if {
    every role in ["a2a-admin", "executive-vp", "ops-manager"] {
        role_matches(role, permissions)
    }
    every role in ["engineering-manager", "line-manager", "a2a-user"] {
        role_matches(role, permissions - {"boards:delete"})
    }
}