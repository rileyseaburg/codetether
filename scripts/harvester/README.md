# Harvester Forgejo review access

`forgejo-cli get /repos/riley/spotlessbinco/pulls/5901` authenticates internally.
No `--token`, copied Vault token, or token printed into a model transcript is
required. JSON and textual diff responses are supported.

The wrapper uses `VAULT_ADDR`, `VAULT_ROLE`, `VAULT_AUTH_MOUNT`, and
`VAULT_K8S_SA_JWT_PATH` from the harvester pod. Each invocation obtains fresh
Kubernetes authentication rather than using an expired shared CLI token.

The dedicated Vault record is `kv/codetether/harvester/forgejo-review` and contains
only `api_base`, `repo`, `username`, a repository-restricted token, its name,
and scopes. Scopes are `read:repository` and `read:issue`. Do not copy the source
account password or its separate GitOps token into this record.

The policy in `deploy/vault/codetether-harvester-forgejo-read.hcl` grants only
read access to that projected record. Append that policy to the existing
`codetether-harvester` Kubernetes role without replacing its other bindings.

Opaque mode rejects writes, other API origins, redirects, and paths outside
the configured repository. PR/review publication remains server-owned. Legacy
explicit-token mode remains available for existing callers.

Harvester agents must use opaque mode. Never extract the credential or put it in
`--token`, shell arguments, command strings, or diagnostics: an outer command
timeout can echo those arguments even when this wrapper redacts its own errors.
After rotation, invoke opaque mode again to obtain the current Vault projection.

Build using `docker/Dockerfile.harvester-forgejo-cli`; its private dockerignore
limits the build context to the wrapper files. No credentials enter the image.
## Native read-only replacement

The image build now includes `codetether-forgejo-read`, a Rust executable with no
third-party Rust dependencies. Run `codetether-forgejo-read get
/repos/OWNER/REPO/pulls/NUMBER.diff` for text or use a JSON API path. It obtains
a fresh Kubernetes login and Vault credential on each invocation, accepts only
GET, checks the credential's repository and API origin, and never follows
redirects. Error messages do not include upstream bodies or credentials.

Configure these additional variables before switching callers:

| Variable | Meaning |
| --- | --- |
| `CODETETHER_REVIEW_VAULT_GATEWAY` | Loopback socket address, e.g. `127.0.0.1:8201`; forwards `/v1/` to Vault over verified TLS |
| `CODETETHER_REVIEW_FORGEJO_GATEWAY` | Loopback socket address forwarding `/` to the exact Forgejo API base over verified TLS |
| `FORGEJO_REVIEW_API_BASE` | Public HTTPS API base, including `/api/v1`; must match the Vault credential |

The existing `VAULT_ROLE`, `VAULT_K8S_SA_JWT_PATH`, `VAULT_AUTH_MOUNT` (default
`kubernetes`) and `FORGEJO_REVIEW_CREDENTIAL_PATH` (default
`kv/data/codetether/harvester/forgejo-review`) retain their meaning. Ambient
`VAULT_TOKEN` is never used. The gateway configuration owns upstream identity
and certificate verification; the Rust executable only connects to loopback.
Responses are bounded to 20 MB, Vault responses to the native client's 1 MiB
limit, and each network request to 25 seconds. API path segments must be literal
ASCII letters/digits or `-_.`; encoded path segments and traversal are rejected.
Query values may use percent encoding except encoded control characters.

The Python `forgejo-cli` remains in the image build until pod gateway configuration and
callers move to the native executable. The Rust replacement deliberately has no
explicit-token write mode; publication belongs to the server. Packaging the
binary alone does not complete that deployment cutover.
