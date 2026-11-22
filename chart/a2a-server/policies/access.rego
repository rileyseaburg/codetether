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
}
