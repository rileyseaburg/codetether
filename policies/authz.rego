# Main authorization policy for A2A Server.
#
# Input schema:
#   input.user.user_id      - string: authenticated user ID
#   input.user.roles        - array[string]: Keycloak realm roles
#   input.user.tenant_id    - string|null: tenant the user belongs to
#   input.user.scopes       - array[string]: API-key scopes (empty for JWT users)
#   input.user.auth_source  - string: "keycloak" | "self-service" | "api_key" | "spiffe"
#   input.user.spiffe_id    - string|null: SPIFFE ID for workload-identity callers
#   input.action            - string: requested permission (e.g. "tasks:write")
#   input.resource.type     - string: resource type (e.g. "task")
#   input.resource.id       - string|null: resource ID
#   input.resource.owner_id - string|null: resource owner's user ID
#   input.resource.tenant_id- string|null: resource's tenant ID
#   input.provenance       - object: optional Agent Provenance Framework claims

package authz

import rego.v1

import data.provenance

default allow := false

# ── Role → Permission mapping ───────────────────────────────────
# Built from data.json at OPA startup.

# Resolve role inheritance (e.g. a2a-admin inherits admin).
effective_roles contains role if {
    some role in input.user.roles
    not data.roles[role].inherits
}

effective_roles contains parent if {
    some role in input.user.roles
    parent := data.roles[role].inherits
}

# Collect all permissions granted by the user's effective roles.
role_permissions contains perm if {
    some role in effective_roles
    some perm in data.roles[role].permissions
}

# ── Core allow rules ────────────────────────────────────────────

# Rule 1: Public endpoints are always allowed.
allow if {
    input.action in data.public_endpoints
}

# Rule 2: Role-based access — user's roles grant the requested permission.
allow if {
    input.action in role_permissions
    provenance.allow
}

# ── Deny reasons (for decision logging) ─────────────────────────

reasons contains "no matching role permission" if {
    not input.action in role_permissions
    not input.action in data.public_endpoints
    not self_billing
    not self_profile
    not self_api_keys
    not self_session_logout
}

reasons contains "tenant mismatch" if {
    input.resource.tenant_id
    input.user.tenant_id
    input.resource.tenant_id != input.user.tenant_id
}

reasons contains reason if {
    some reason in provenance.reasons
}

# A verified user may manage their own subscription without a platform billing
# administrator role. API keys remain subject to api_keys scope enforcement.
self_billing if {
    input.action in {"billing:read", "billing:write"}
    input.resource.type == "user_billing"
    input.resource.owner_id == input.user.user_id
    input.user.user_id != ""
    input.resource.tenant_id == input.user.tenant_id
    input.user.tenant_id != ""
    input.user.auth_source in {"keycloak", "self-service", "api_key"}
}

allow if {
    self_billing
    provenance.allow
}

# A verified user may inspect their own durable profile. API-key callers must
# additionally hold users:profile (or users:*) through the combined access gate.
self_profile if {
    input.action == "users:profile"
    input.resource.type == "user_profile"
    input.resource.owner_id == input.user.user_id
    input.user.user_id != ""
    input.user.auth_source in {"keycloak", "self-service", "api_key"}
}

allow if {
    self_profile
    provenance.allow
}

# Account holders manage only their own keys. API-key callers still need scopes.
self_api_keys if {
    input.action in {"api_keys:read", "api_keys:write", "api_keys:delete"}
    input.resource.type == "user_api_keys"
    input.resource.owner_id == input.user.user_id
    input.user.user_id != ""
    input.user.auth_source in {"keycloak", "self-service", "api_key"}
}

allow if {
    self_api_keys
    provenance.allow
}

# Users may revoke their own login sessions; combined access still checks scopes.
self_session_logout if {
    input.action == "sessions:delete"
    input.resource.type == "user_login_session"
    input.resource.owner_id == input.user.user_id
    input.user.user_id != ""
    input.resource.tenant_id == input.user.tenant_id
    input.user.tenant_id != ""
    input.user.auth_source in {"keycloak", "self-service", "api_key"}
}
allow if {
    self_session_logout
    provenance.allow
}
