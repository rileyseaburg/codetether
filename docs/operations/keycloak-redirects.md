# Keycloak development login redirects

The native `codetether-keycloak-redirects` command replaces
`scripts/update_keycloak_redirects.py`. It adds callback patterns and web
origins while preserving existing client settings. It has no embedded
administrator credentials and does not perform password-grant login.

Build the command:

```sh
cargo build --manifest-path rust-api/Cargo.toml --locked --offline \
  --bin codetether-keycloak-redirects
```

Provide a short-lived Keycloak administrator access token in a file readable
only by the operator. Configure a loopback gateway that forwards to the
intended Keycloak server with upstream TLS hostname and certificate verification.
The gateway must preserve `/admin/realms/...` paths and bearer headers.

```sh
export KEYCLOAK_ADMIN_GATEWAY=127.0.0.1:8181
export KEYCLOAK_ADMIN_TOKEN_FILE=/run/user/1000/keycloak-admin-token
rust-api/target/debug/codetether-keycloak-redirects \
  quantum-forge a2a-monitor https://192.168.50.101:3004
```

This reads the exact client and prints the proposed URI arrays without writing.
To apply the same addition:

```sh
rust-api/target/debug/codetether-keycloak-redirects --apply \
  quantum-forge a2a-monitor https://192.168.50.101:3004
```

It adds `https://192.168.50.101:3004/api/auth/*` to `redirectUris` and
`https://192.168.50.101:3004` to `webOrigins`. Multiple origin arguments are
supported. Use the actual UI scheme, hostname and port shown by `make dev`.
Origins cannot contain paths, queries, credentials or wildcards. Existing
entries remain in their original order; repeated additions do not issue PUT.

The command uses the [Keycloak Admin REST client endpoints](https://www.keycloak.org/docs-api/latest/rest-api/index.html#_clients).
It rejects missing, ambiguous and mismatched clients, updates the fetched
client representation, and reads it back to verify all existing and requested
URI entries. Output contains only URI arrays and change flags, never the full
client representation or client secret. Responses are bounded by the native
HTTP client's 1 MiB limit; each request times out after 25 seconds. Redirects
are not followed and writes are not automatically retried.

Serialize administrator edits to the same client: this API workflow is not an
atomic compare-and-set, so another writer can race the read/modify/write.
After a transport failure or failed verification, inspect the client before
retrying. This configures allowed login redirects; it does not replace an
end-to-end browser login test or rotate any existing credentials.
