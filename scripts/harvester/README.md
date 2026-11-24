# Native harvester Forgejo review access

`forgejo-cli get /repos/OWNER/REPO/pulls/NUMBER` authenticates internally.
The harvester image installs the Rust `codetether-forgejo-read` executable under
both names. JSON and textual diff responses are supported. The old Python CLI,
credential helper, and explicit-token write mode have been removed. Publication
remains server-owned; do not extract a token or put one in shell arguments.

Each invocation obtains fresh Kubernetes authentication using `VAULT_ROLE`,
`VAULT_AUTH_MOUNT` (default `kubernetes`) and `VAULT_K8S_SA_JWT_PATH`, then reads
`FORGEJO_REVIEW_CREDENTIAL_PATH` (default
`kv/data/codetether/harvester/forgejo-review`). Ambient `VAULT_TOKEN` is never used.
The projected record contains `api_base`, `repo`, and a repository-restricted
`token`. Use `read:repository` and `read:issue` scopes. Do not include an account
password or GitOps token. The existing policy is
`deploy/vault/codetether-harvester-forgejo-read.hcl`.

## Chart configuration

Build `docker/Dockerfile.harvester-forgejo-cli`, select that new harvester image,
and enable the gateway configuration for persistent harvesters and task Jobs:

```yaml
harvester:
  vault:
    enabled: true
    role: codetether-harvester
    tokenSecret:
      name: ""
  reviewAccess:
    enabled: true
    image: nginx@sha256:b50897d5c7b1aa08067c3d90c5e8b3e47ec4e3c91c91446f67820228f7b41e34
    vaultOrigin: https://vault.example
    apiBase: https://forgejo.example/api/v1
```

The image above was used for the local gateway validation. A replacement must
provide nginx, wget, and the trusted CA bundle at
`/etc/ssl/certs/ca-certificates.crt`. Use an image containing your private CA
roots if needed. TLS verification cannot be disabled by these chart values.
The `apiBase` must match the scoped Vault record. Vault's review gateway origin
is configured separately from the agent's existing `harvester.vault.address`.

This uses [Kubernetes native sidecars](https://kubernetes.io/docs/concepts/workloads/pods/sidecar-containers/) (`initContainers` with
`restartPolicy: Always`), available by default from Kubernetes 1.29. The gateway
starts before the worker and does not keep a completed task Job alive. It runs
as UID 1000 with a read-only root filesystem and a memory-backed temporary
volume. Neither listener is exposed as a Service: Vault listens on loopback
8201 and Forgejo on loopback 8202. Access logging is disabled. Upstream hostname
and [certificate verification](https://nginx.org/en/docs/http/ngx_http_proxy_module.html#proxy_ssl_verify), SNI, and TLS 1.2/1.3 are enabled; redirects and
upstream retries are not followed.

The chart supplies `CODETETHER_REVIEW_VAULT_GATEWAY`,
`CODETETHER_REVIEW_FORGEJO_GATEWAY`, and `FORGEJO_REVIEW_API_BASE`. For another
runtime, supply those variables and equivalent local gateways yourself.
The Forgejo gateway maps `/` to the exact public API base, including `/api/v1/`.
The Rust client has no third-party Rust dependencies; NGINX supplies TLS as a
separate service. No production image or cluster was changed by this source
cutover; existing deployments continue using their selected image.

## Limits and verification

The command accepts only GET within the credential repository. It rejects
ambiguous or encoded path segments, traversal, other origins, and redirects.
Query values may use percent encoding except encoded control characters.
Responses are bounded to 20 MB, Vault responses to 1 MiB, and each network
request to 25 seconds. Errors omit upstream response bodies and credentials.

```sh
cargo test --manifest-path rust-api/Cargo.toml --locked --offline --test harvester_review
cargo test --manifest-path rust-api/Cargo.toml --locked --offline --test harvester_chart -- --ignored
```

The chart tests require Helm. Local NGINX validation also exercised a complete
Rust → Vault TLS → scoped Forgejo TLS read and verified rejection of an
untrusted upstream certificate.
