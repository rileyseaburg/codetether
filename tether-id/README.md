# tether-id

**Secretless agentic identity for Rust:** SPIFFE/SPIRE JWT-SVIDs, OAuth 2.1 federated client authentication + RFC 9449 DPoP, and automatic SCIM 2.0 cryptographic identity provisioning.

## Why `tether-id`?

AI agents and autonomous workers should never carry long-lived API keys or static client secrets. `tether-id` provides small, transport-agnostic Rust crates that compose the full zero-trust agent identity lifecycle:

```text
1. Workload ──► SPIRE agent (socket / rotating SVID file) ──► JWT-SVID (sub=spiffe://..., aud=<issuer>, no iss)
2. Workload ──► IdP / Keycloak OAuth 2.1 token endpoint
                grant_type=client_credentials
                client_assertion_type=urn:ietf:params:oauth:client-assertion-type:jwt-spiffe
                client_assertion=<JWT-SVID>   (no client_id, no client_secret)
                DPoP: <RFC 9449 proof>
            ◄── DPoP-bound OAuth 2.1 access token
3. Control Plane ──► SCIM 2.0 /Users (+ Agent extension) ──► idempotent cryptographic identity binding
4. Resource API  ──► tether-id-verify (DPoP or direct JWT-SVID) ──► VerifiedPrincipal ──► OPA / Cedar
```

## Workspace crates

| Crate | Purpose |
| --- | --- |
| `tether-id-spiffe` | SPIFFE ID parsing/validation, rotating JWT-SVID file reader (`spiffe-helper` pattern), SPIRE socket validation, Ed25519 JWK trust-bundle verification (strict SPIFFE rules: no `iss` required, short TTL, exact `sub`/`aud`) |
| `tether-id-oauth21` | `jwt-spiffe` OAuth 2.1 client-assertion request builder (fail-closed, omits `client_id`), RFC 9449 DPoP proof signing (`EdDSA`), verification (`jkt`, `htu`, `htm`, `ath`, `iat` window), and replay guard |
| `tether-id-scim` | Deterministic cryptographic agent identity (`spiffe_id` + Ed25519 public JWK → thumbprint & `externalId`), SCIM 2.0 User + Agent extension models, and idempotent SCIM reconciler (`create` / `patch` / `deprovision`) |
| `tether-id-verify` | Fail-closed HTTP request verifier accepting `Authorization: DPoP <jwt>` + `DPoP: <proof>` or direct `Authorization: Bearer <jwt-svid>`, producing a `VerifiedPrincipal` and OPA policy input |
| `tether-id` | Facade crate re-exporting all four modules |

## Quick check

```bash
cargo test --manifest-path tether-id/Cargo.toml
```

See [docs/RFC-0001-agent-identity.md](docs/RFC-0001-agent-identity.md) for the full protocol contract and security invariants.
