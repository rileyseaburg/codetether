package tenant_directory_test

import rego.v1
import data.access

test_super_admin_lists_global_tenants if {
    access.allow with input as {
        "user": {"user_id": "global", "roles": ["super-admin"], "tenant_id": "one", "auth_source": "keycloak", "scopes": []},
        "action": "tenants:list",
        "resource": {"type": "tenant_administration"},
    }
}

test_admin_does_not_gain_super_admin_listing if {
    not access.allow with input as {
        "user": {"user_id": "admin", "roles": ["admin"], "tenant_id": "one", "auth_source": "keycloak", "scopes": []},
        "action": "tenants:list",
        "resource": {"type": "tenant_administration"},
    }
}

test_directory_role_does_not_gain_admin_writes if {
    not access.allow with input as {
        "user": {"user_id": "global", "roles": ["super-admin"], "tenant_id": "one", "auth_source": "keycloak", "scopes": []},
        "action": "admin:access",
        "resource": {"type": "tenant_administration"},
    }
}
