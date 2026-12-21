# RFC-0001: Secretless Agent Identity with SPIFFE, OAuth 2.1 + DPoP, and SCIM 2.0

## 1. Goals

- Eliminate static client secrets and long-lived bearer tokens for AI agents and workers.
- Match the SPIRE + Keycloak federated client authentication contract:
  - `grant_type=client_credentials`
  - `client_assertion_type=urn:ietf:params:oauth:client-assertion-type:jwt-spiffe`
  - `client_assertion=<JWT-SVID>`
  - Explicitly omit `client_id` and forbid client-secret fallback.
- Bind issued OAuth 2.1 access tokens to an agent's ephemeral or workload cryptographic key via **RFC 9449 DPoP** (`EdDSA` / Ed25519, JWK thumbprint `cnf.jkt`).
- Register and reconcile agent cryptographic identities automatically via **SCIM 2.0** (`urn:ietf:params:scim:schemas:core:2.0:User` + `urn:ietf:params:scim:schemas:extension:tetherid:2.0:Agent`).
- Keep every crate transport-agnostic and fail-closed so both stdlib servers (`rust-api`) and async runtimes (`codetether-agent`) can share the same verification logic.

## 2. Security Invariants

1. **No `iss` requirement on SPIFFE JWT-SVIDs**: per SPIFFE JWT-SVID specification, `sub` carries the trust domain (`spiffe://<trust-domain>/...`) and `iss` may be absent.
2. **Bounded lifetimes**: verifiers enforce a configurable maximum SVID lifetime (default 600s, aligned with Keycloak's 10-minute recommendation) and reject expired or not-yet-valid credentials.
3. **Fail-closed on configured identity**: if a rotating SVID file path is configured and unreadable/empty, callers return an explicit error rather than falling back to unauthenticated requests.
4. **No secret leakage**: credentials and assertions are held in memory (with `Zeroize` on private key material) and never logged or passed via CLI arguments.
5. **DPoP replay & URL binding**: DPoP proofs bind `htm`, canonical `htu` (derived from server-configured external origin, never untrusted `Host` headers), `iat` freshness window, `ath` (SHA-256 of access token), and unique `jti` replay tracking.
6. **Deterministic SCIM reconciliation**: an agent's SCIM `externalId` is deterministically derived from `sha256("tether-id:v1:" || spiffe_id)` so repeated registrations converge idempotently without creating duplicate identities.
