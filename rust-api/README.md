# Rust control-plane migration

This is the standard-library-only replacement under construction for the
Python control plane. Its HTTP listener runs, but application services are not
ready for cutover. The separate
`codetether-agent` repository remains the agent/worker runtime.

No third-party dependencies are used. `cargo tree` should show only this package.

`postgres::execution_create::create` persists a routed task under an authorized
writable workspace binding. It rechecks the stored workspace tenant/path while
holding a shared lock, inserts a pending task without overwriting an existing ID,
and publishes the committed snapshot. The caller supplies a stable generated ID
for reconciliation after an unknown commit. The operation does not accept caller
execution state or worker assignment.

The shared runtime exposes `POST /v1/agent/tasks` with `tasks:write` and writable
workspace authorization. JSON requires `workspace_id`, `title`, and `prompt`;
optional fields are `agent_type`, integer `priority`, `model`, `model_ref`,
`target_agent_name`, and `worker_personality`. Unknown fields, arbitrary metadata,
and caller-supplied execution state are rejected. Routing and identity metadata
are prepared server-side. Success returns HTTP 201 with the task and a `Location`
header. Publication failure preserves success with a publication-error header;
an unknown commit returns HTTP 503 and `task_id` for reconciliation. Production
credential verification, worker delivery, and CLI activation remain pending.

The shared runtime supports user-authorized `GET /v1/agent/tasks`, returning a
JSON array from the tenant-scoped execution repository. Filters are `status`,
`workspace_id` (or `codebase_id`), and `worker_id`; `limit` defaults to 100
(1–200), and `offset` defaults to 0 (maximum 4096). Results preserve repository
priority order, omit tasks denied by resource policy, and paginate after access
checks. Invalid/duplicate query fields return 422; policy/storage failure returns
an error rather than partial results. Tenant listings above 4096 records are
rejected pending database-level pagination. This is a UI listing, not worker polling.

See the [native worker execution contract](../docs/rust-worker-execution.md) for
implemented claim, renewal, checkpoint and completion behavior and cutover gaps.

The shared REST/MCP execution repository atomically cancels queued run records
when cancelling a pending or assigned task. It preserves terminal history and
rejects conflicting run tenants or running active runs. Running-process
cancellation still requires worker protocol integration.

Native task claiming (`postgres::execution_claim`) now locks the registered
worker, task, workspace, and active run before assigning a lease. It checks
tenant ownership, worker targeting, capabilities, and workspace eligibility;
concurrent workers cannot both claim the same task. Reclaims preserve checkpoints,
and expired leases can transfer ownership. Legacy run rows with no tenant inherit
the verified task tenant; conflicting tenants are rejected. Task and run updates
commit together, and an unconfirmed commit returns an explicit unknown outcome.
The shared HTTP runtime exposes `POST /v1/agent/tasks/{id}/claim` with verified
worker credentials. An optional JSON body accepts `lease_seconds` (1–3600,
default 600); a supplied `worker_id` must match the verified identity. Body tenant
IDs never establish ownership. Claims return the run receipt, 403 for ineligible
workers, 409 for conflicting claims, or 503 for unavailable storage or an unknown
commit outcome. This route is covered by PostgreSQL-backed HTTP tests; production
credential verification and CLI route activation remain pending.

`postgres::execution_finish` persists terminal execution results in one
transaction. The registered worker must own the running task and the specified
running run with an unexpired lease in the same tenant. Successful completion
stores the task result/error and run summary/error, records completion time and
runtime, and clears the lease expiry. Stale workers, expired leases, mismatched
runs, and repeated completions cannot overwrite results. Unconfirmed commits
return an unknown outcome and require reconciliation rather than blind replay.
The shared runtime exposes `POST /v1/agent/tasks/{id}/complete`. Its JSON body
requires `run_id` and terminal `status` (`completed`, `failed`, or `cancelled`),
with optional string/null `result` and `error`. A supplied `worker_id` must match
the verified credential. It returns the committed run receipt; stale leases or
repeated completion return 409. PostgreSQL-backed HTTP tests cover completion
and commit failure. Completion calls the shared execution publisher only after a
confirmed commit, using the task snapshot captured inside that transaction.
Publisher failure preserves HTTP 200 and adds `X-CodeTether-Publication-Errors: 1`;
it does not replay the transaction. Production notification delivery, durable
delivery retries, and CLI activation remain to be wired.

The shared runtime also exposes `POST /v1/agent/tasks/{id}/renew`. Supply the
claimed `run_id` and optional `lease_seconds` (1–3600, default 600). Only the
verified worker owning the running task and its unexpired run can renew. The
transaction advances the heartbeat and expiry without shortening an existing
lease within the execution deadline; it never resurrects an expired or completed run. Failed commit confirmation
returns `renewal_outcome_unknown` with HTTP 503. Renewal does not publish task
completion events. Production worker integration remains part of the cutover.

Renewal optionally accepts `checkpoint` (a JSON object, at most 512 KiB when
encoded) together with `checkpoint_seq` (1–2147483647). Both fields are required
when saving progress. The sequence must exceed the stored sequence; duplicate or
older writes return 409 without changing the checkpoint or lease. Progress and
lease updates commit together. Renewal without these fields preserves the last
checkpoint, and the next successful claim returns it for resumption. After an
unknown commit outcome, reconcile the stored sequence before retrying a write.

`GET /v1/agent/tasks/{id}/run` supplies the verified worker's latest recorded
run and task status in one PostgreSQL statement, including checkpoint sequence,
lease expiry, result and error. Both task ownership and run tenant/lease owner
are checked; unavailable ownership returns 404. The snapshot is read-only and
does not authorize execution or prove rollback when missing. Production worker
reconciliation still needs to consume this route.

Claim, renewal and read receipts expose `execution_deadline`, calculated from the
run's original start and stored timeout (600 seconds if null). Leases cannot
extend past it, and claims, renewals and completions reject writes at or after
it. Reclaiming preserves the original deadline. The internal
`postgres::execution_timeout::sweep` operation atomically fails expired task/run
pairs in a trusted tenant, with a limit of 1–100 tasks. It skips locked tasks and
ambiguous multiple-active-run records, and publishes snapshots only after commit.
Production scheduling and stopping remote execution remain to be integrated.

`postgres::timeout_worker::Worker` owns periodic timeout sweeps for one explicitly
configured tenant. It sweeps immediately, then waits for the configured interval,
and exposes sweep/expiration/failure/publication counters. Unknown commit outcomes
halt the worker for reconciliation; ordinary dependency failures are observed and
retried on a later tick. Shutdown interrupts the interval wait and joins any
in-flight sweep and publication callback. The production executable does not yet
create these workers; remote process stopping also remains unconnected.

```sh
cargo test --manifest-path rust-api/Cargo.toml
cargo clippy --manifest-path rust-api/Cargo.toml --all-targets -- -D warnings
```

For a complete regular check, run `./rust-api/check.sh` from the repository root.
The script resolves its own crate directory. It rejects third-party normal, build, or test dependencies, runs Clippy with
warnings treated as errors, and runs the regular test suite. Cargo runs locked
and offline. Install Rust (including Clippy), `redis-server`, `opa`, and `helm`
first; the script does not install tools.

Run `./rust-api/check.sh postgres` separately for the PostgreSQL integration
suites. This requires Docker, OPA, and an already available `postgres:16-alpine`
image. Tests create disposable containers and private Unix sockets; they do not
use `DATABASE_URL` or a shared application database. The PostgreSQL tests run
serially to avoid launching all database fixtures at once.

Run the native candidate on loopback with an existing PostgreSQL Unix socket
(replace the database role/name and socket path for your local peer/trust setup;
no Python process is involved):

```sh
cargo run --manifest-path rust-api/Cargo.toml -- \
  --listen 127.0.0.1:8003 \
  --postgres-socket /var/run/postgresql/.s.PGSQL.5432 \
  --postgres-user codetether --postgres-database codetether
curl http://127.0.0.1:8003/health/live
curl -i http://127.0.0.1:8003/health/ready
```

The executable bundles the base schema and numbered migrations at build time;
a copied binary needs no Python source tree or external SQL files to initialize
its database. Use `--migrations DIR` only to supply an explicit replacement plan.
Builds currently obtain the numbered SQL from `a2a_server/migrations`.

Startup initializes the base schema and applies missing numbered migrations
under an advisory lock before opening the listener. A migration failure exits
with a nonzero status. Add `--migrate-only` to exit after database setup without
serving HTTP. Database settings are explicit; the binary does not read
`DATABASE_URL`, start PostgreSQL, or support password/TLS authentication yet.
For transport diagnostics without any database, use
`cargo run --manifest-path rust-api/Cargo.toml -- --probe-only`.
Probe mode rejects database options and cannot perform migrations.

`/health/live` returns 200. `/health` and `/health/ready` deliberately return 503
until identity, persistence, and dispatch are connected. The root A2A endpoints
also return 503 rather than claiming to execute work. The CLI refuses non-loopback
addresses. The existing `make dev` remains the working Python + UI entry point.

The initial transport supports HTTP/1.0 and HTTP/1.1 origin-form requests,
Content-Length and chunked request bodies, separate trailers, and HEAD responses.
It closes each connection after one response. It is not a general-purpose HTTP
server or a complete replacement for the current streaming API yet: TLS,
WebSocket upgrades, general response streaming, persistent connections, and compressed
transfer codings remain unimplemented. `Expect` requests return 417.

Resource limits are 8 KiB per line, 32 KiB per header section, 100 fields, and
1 MiB per body. Four request worker threads, four stream worker threads, and
sixteen pending request connections are the defaults; requests have a five-second total read deadline and responses have a
separate write deadline. Saturated queues return 503. Framing choices are based
on [RFC 9112](https://www.rfc-editor.org/rfc/rfc9112.html); the tests are targeted
checks, not an HTTP conformance certification.

Implemented foundations:

- Bounded JSON decoding with exact numbers, Unicode escape handling, duplicate
  key rejection, and errors that do not echo request data.
- JSON encoding that preserves object insertion order (needed for legacy
  content-to-text conversion), with order-independent object equality.
- The current Python API's task-state names, legacy `pending` alias, terminal
  classification, and transition matrix.
- A2A error registry, detailed JSON-RPC error envelopes, REST problem details,
  and plain REST errors, checked against 405 captured Python formatter cases.
- Root JSON-RPC request validation and response envelopes, checked against 52
  captured Python model cases. This preserves existing field omission and
  integer-ID coercion separately from the detailed A2A error format.
- File content, message parts, messages, artifacts, and structured task status
  models, checked against 393 Python acceptance/output fixtures. Legacy parts,
  field aliases, null omission, Unicode representation, and numeric text
  conversion remain compatible with those reference cases.
- The operational Task model and its A2A-only projection, checked against 177
  Python fixtures, including internal fields, progress validation, defaults,
  legacy pending status, and nested artifacts/messages.
- Standard-library timestamp parsing and formatting, checked against 288
  Python fixtures covering ISO forms, offsets, epoch conversions, leap years,
  calendar limits, and overflow. Default task timestamps use the system clock.

Python consumers have not been switched. These implementations do not yet prove
end-to-end API parity. In particular, JSON duplicate-key rejection is deliberately
stricter than Python's default decoder and must be covered in API contract tests.
The error constructors that build domain-specific messages, exception conversion,
and root request dispatch remain to be migrated. Problem timestamps are currently
explicit formatter inputs; the production clock adapter remains to be wired.
Local Redis task persistence is implemented as a separate component, using a
bounded RESP2 client with explicit credentials and database selection. It supports
insertion, lookup, listing, deletion, status/message updates, worker claims, and
owner-checked release. Existing hash fields are readable; additive fields preserve
artifacts, history, metadata, and model references. Duplicate insertion returns a
conflict instead of overwriting an existing task.

Compare-and-save scripts keep native task changes and status indexes atomic.
Unknown fields survive updates. Indeterminate connection failures are returned
without automatically retrying a potentially committed operation. This component
supports standalone Redis over loopback TCP or a Unix socket; remote TLS and Redis
Cluster are not implemented. Legacy Python writers do not share these atomicity
guarantees, so mixed-writer cutover still requires coordination.

Redis integration tests require `redis-server` on PATH on Unix. They launch
isolated processes on private Unix sockets with independent temporary data
directories, and test restart persistence, competing claims, legacy hashes,
credentials, and database isolation. They do not connect to running app services.

`TaskService` now wraps durable creation, reads, listing, deletion, changes, and
cancellation. It emits the existing managers' status-event shape only after a
successful commit. Subscriptions are task-scoped, capped at 4096 per service,
and removed when their subscription handle is dropped. Callbacks run outside
the registry lock; a panicking callback cannot undo storage or skip the others.
Delivery is synchronous and process-local. Callbacks must return promptly;
asynchronous Python handlers, cross-process delivery, durable replay, and SSE
transport are not replaced by this adapter yet. Concurrent calls do not guarantee
event ordering. Callers currently supply creation IDs and timestamps.

The repository and lifecycle service are not connected to HTTP handlers yet.
PostgreSQL persistence and dispatch remain to be migrated; the candidate API
still reports unavailable readiness.

The transport-independent task dispatcher now implements `tasks/get` and
`tasks/cancel` against the durable lifecycle service. Every supported operation
requires a request-scoped `TaskAccess` check before storage access; no default
allow implementation is provided. A production adapter must verify identity,
OPA permission, and resource tenancy. This boundary is not itself authentication
or authorization verification and is not connected to the public listener.
Results preserve the Python handlers' snake_case fields and explicit nulls,
checked against 58 captured outputs. The optional history limit is validated but
does not truncate history, matching current Python behavior. Invalid parameters
and storage failures use redacted error text rather than Python exception dumps.
Other RPC methods, production security adapters, and HTTP wiring remain pending.

The local OPA client evaluates the repository's authorization, tenant, API-key,
and ownership rules over loopback HTTP. It uses the
[OPA Data API](https://www.openpolicyagent.org/docs/rest-api), accepts only explicit
boolean decisions, and reports undefined/malformed decisions or transport failures
as errors. It has no fail-open mode, cache, or local policy fallback. Callers must
supply verified identity and authoritative resource context; this client does not
validate identity claims or automatically combine the separate policy rules.

`Rule::Access` uses the new `policies/access.rego` entrypoint to combine base
authorization, tenant isolation, and API-key scopes in one OPA evaluation. The
individual rule methods remain available for explicit checks. The input builder
preserves the Python role/default mapping for well-typed authenticated contexts,
with 60 reference cases. It rejects missing user identity and malformed role,
scope, tenant, or provenance types. It does not verify credentials. `RoleConfig`
accepts the known role set and default roles explicitly; production configuration
loading and authenticated request integration remain outstanding. The new Rego
file must be included in the policy bundle before using `Rule::Access`; an old
bundle without it returns an undefined decision and does not grant access.

The Helm chart now packages this entrypoint and the current canonical policies.
`policy_bundle` tests require `helm` on PATH and verify that the chart's policy
copies match `policies/`, that rendered policy content is complete, and that each
enabled server deployment includes the OPA sidecar and policy checksum. When
editing a canonical policy, update its copy in `chart/a2a-server/policies/` too.
These deployment checks do not deploy the chart or switch its Python entrypoint.

`PolicyAccess` now connects task dispatch to the combined OPA decision. It first
calls an `IdentityVerifier`, then resolves authoritative resource scope and
ownership, and rejects failed lookups, mismatched task IDs, or empty tenant IDs.
Global resources require an explicit `ResourceScope::Global` result. Neither
request metadata nor a missing lookup supplies that scope. Production identity
and resource-resolver implementations are still required; integration tests use
synthetic adapters and the real OPA policies. This does not make the listener
authenticated or ready for cutover. The production storage adapter must also
keep authorization scope consistent with the subsequent task operation.

`RoleConfig::load` reads a bounded policy data file and preserves its custom role
names. It validates configured default roles and fails on missing or malformed
data instead of silently substituting built-ins. Application startup still needs
to supply the policy path and configured defaults when wiring these components.

Keycloak session persistence is now a separate native Redis component. It reads
the legacy `kc:session:` record and token-index layout, retains the 24-hour Redis
TTL, checks the stored token expiry, and supports local deletion with the removed
record returned for a future provider-logout call. Reading updates last activity
only on the returned session, matching the current Redis-backed Python behavior.
Public metadata excludes access/refresh tokens; session objects have no Debug
formatter. Integration tests use only synthetic tokens and isolated Redis.

Session writes/deletes update their token indexes atomically. Rotation removes
the old index, and lookup verifies the index still refers to the exact token.
Token collisions across session IDs return conflict; reserved `token:` session
IDs and malformed records are rejected. There is no in-memory failure fallback.
These are deliberate tightening changes from the Python storage implementation.
The store is not an identity verifier and is not wired into login or HTTP yet.
OAuth refresh/logout calls and migration from mixed Python writers remain to be
completed before cutover.

Refresh storage uses `begin_refresh` and `finish_refresh`: a single-use snapshot
is captured before contacting Keycloak, then the verified replacement is saved
only if the original record still exists unchanged. A logout or a competing
rotation makes that commit fail; it is never retried against a newer record.
The replacement must retain the user, tenant, realm, and session ID and have a
nonexpired access-token deadline. An expired old access token can still begin
refresh, because refresh-token validity is checked by Keycloak. The generic
`store` operation is for login results and must not be used to finish refresh.
The provider adapter must still verify returned tokens, handle provider logout
and failed local commits, and use distinct session IDs for separate logins.

Keycloak claim-policy helpers preserve the public-issuer/transport separation
and the existing `aud`-or-`azp` audience rule for well-typed claims, checked against
45 Python fixtures. Realm selection accepts only the configured issuer base and
a bounded, unencoded realm path segment, preventing token-selected hosts or path
traversal. Malformed audience types are rejected instead of string-coerced.
The candidate claim policy requires integer `exp`, accepts optional integer
`nbf`, and rejects use at or after expiry with no clock-skew allowance. The time
boundaries follow [RFC 7519](https://www.rfc-editor.org/rfc/rfc7519.html#section-4.1.4);
requiring expiry and restricting date types are deliberate tighter input rules
that need coverage in the eventual login cutover tests.

These helpers neither decode nor cryptographically verify JWTs and never return
an authenticated identity. Signature algorithms, key selection/rotation, trusted
key transport, and production integration are still pending. Realm names outside
ASCII letters, digits, `.`, `_`, and `-` are currently rejected; deployment realm
inventory must be checked before rollout.

`UnverifiedToken` now parses bounded RS256 compact JWTs while retaining the exact
original signing bytes. It rejects other algorithms, duplicate JSON fields,
noncanonical base64url, critical-header extensions, and embedded keys or key URLs.
Its name and accessors explicitly mark decoded claims as unverified, and it has
no Debug formatter. Trusted-JWKS selection rejects duplicate key IDs, conflicting
key purpose/algorithm, private key fields, and RSA sizes outside 2048–8192 bits.
This supports the [JWS compact format](https://www.rfc-editor.org/rfc/rfc7515.html)
and [RSA key parameters](https://www.rfc-editor.org/rfc/rfc7518.html); it is not a
general JOSE implementation. Bounds are 64 KiB per token, 8 KiB decoded header,
32 KiB decoded claims, and 64 keys in a 256 KiB JWKS document.

Tests use a synthetic RS256 token generated and verified with OpenSSL before
capture; its private key was discarded. Running the tests needs no OpenSSL.
Parsing and selecting a key do not verify the signature. No signature verifier,
trusted JWKS transport, or authenticated identity is provided by this component.

The HTTP transport now supports bounded server-sent events through
`Outgoing::Events`, alongside buffered responses. JSON event frames follow the
[SSE format](https://html.spec.whatwg.org/multipage/server-sent-events.html), with
validated event/ID fields and a 64 KiB JSON payload limit. Each stream has an
explicit queue capacity (1–1024 events); publishers never wait on network writes.
Overflow disconnects the stream instead of silently continuing after lost events.
Idle streams send heartbeat comments every 15 seconds. Write deadlines apply per
frame, shutdown interrupts idle streams, and a final event can close the stream.
An attached subscription guard is dropped on completion or disconnect.

Real-socket tests cover immediate delivery, final-event closure, overflow, HEAD,
and shutdown. A Redis-backed task cancellation is also delivered through the
native SSE transport in an integration test. Streams use a separate bounded pool;
`ServerConfig.workers` sets each pool's worker count and the active stream limit.
Admission permits count queued and running streams together. Excess streams
receive 503 and release their subscription, while ordinary request workers remain
available. Replay/reconnection semantics and
authenticated streaming routes remain required before production cutover. The
candidate binary still exposes no task or streaming endpoint.

Worker replay components now mirror `stream_epoch.py`, `stream_emit.py`,
`replay_ring.py`, and `sequencer_store.py`: advisory/control events stay
unsequenced, state events get `epoch.sequence` IDs, and reconnect decisions
return retained frames or an unsequenced `resync-required` event. Defaults retain
1024 events within 4 MiB per worker. The worker-store bound is explicit; reaching
it rejects a new registration instead of evicting another worker's replay state.
State survives connections within the process; restart requires a new epoch.
Epoch minting currently uses Unix OS entropy and has no non-Unix adapter yet.

The native replay bound counts UTF-8 bytes rather than Python character counts.
Cursors must use canonical unsigned decimal sequence numbers. JSON whitespace
and SSE field order may differ from Python, while event names, IDs, and payloads
retain their meaning; replay within the native ring returns identical frames.
Tests cover 55 Python resume decisions, gap replay, advisory classification,
window/epoch resync, byte bounds, and worker-state retention.

`WorkerStreams` now registers live subscriptions under the same lock used to
publish events and capture replay. Replay frames are sent as a bounded prefix
before the live queue, so replay length does not consume live queue capacity.
Worker/subscriber limits are explicit. Overflow disconnects a slow subscriber
while retaining sequenced events for reconnect. Dropped streams unregister their
subscription; permanent worker removal closes subscribers and discards the epoch.
Unique subscription IDs prevent cleanup of an old connection from removing a
new registration's subscription. Socket tests cover concurrent publication and
resume, resync-before-live ordering, overflow/reconnect, and stale cleanup.
The hub is process-local and requires authenticated callers. Production worker
routes and the real worker-client acceptance experiments are still outstanding.

The HTTP client supports bounded Content-Length, chunked, and connection-close
responses with a total request deadline. It does not use proxies, follow redirects,
retry requests, or connect beyond loopback. TLS and remote service support remain
pending. OPA integration tests require `opa` on PATH; they launch a separate local
process with this repository's policy files and check roles, tenant separation,
API-key scopes, ownership, undefined decisions, and service failure.

See [migration scope](../docs/rust-api-consolidation.md) for the remaining work
and unresolved system-library/service boundary.

The Redis event broker now publishes the legacy `type`/`data`/`timestamp`
envelope to `events` and `events:{type}`, and supports task-update payloads.
Both publications run in one Redis script without automatic retry after an
uncertain outcome. Returned subscriber counts are not delivery acknowledgements.
Subscriptions use dedicated connections with a confirmed subscription ACK,
bounded RESP parsing, idle waits, and terminal disconnect/framing errors.
Callers must explicitly replace a disconnected subscription. Malformed event
JSON is rejected without corrupting the next framed message. Required envelope
fields and matching channel/type are validated more strictly than Python's
missing-field defaults.

Redis pub/sub is live, non-durable delivery; database selection does not isolate
its channels. It does not authenticate event authors. Tests use private Redis
instances and cover legacy envelopes, global/specific delivery, credentials,
idle waits, malformed messages, database behavior, and server restart. Agent
registry, proactive-rule callbacks, message publication, and wiring to worker
streams remain to be ported. No production route uses this broker yet.

`registry::Registry` ports the Redis storage operations for agent registration,
unregistration, heartbeats, record lookup, and index candidates. It preserves
card JSON and unknown hash fields in the legacy `agents:{name}` layout. Routing
roles and instance IDs are inferred from colon-separated names when no role is
provided; omitted optional fields retain their stored values. Mutations and
registration events execute in a single Redis script. Index types are checked
before writes, and indeterminate failures are not retried. Redis scripts do not
provide rollback on arbitrary runtime errors. This implementation targets a
standalone Redis service, not Redis Cluster.

Role changes remove old membership and unregister removes role membership,
fixing stale indexes in the Python implementation. Reserved names that collide
with index keys are rejected. Heartbeats update existing records without
reactivating them. Tests cover persistence across restart, event delivery,
role changes, retained fields, invalid indexes, and key collisions. This is a
storage layer: callers must validate the full AgentCard schema and authorize
the operation. Candidate names still need the discovery liveness filter and
stale-record cleanup; no public discovery endpoint uses this layer yet.

Registry `scan` now separates live storage candidates from stale evidence using
naive UTC heartbeat age. It retains Python's strict `age > limit` cutoff,
future-clock tolerance, disabled filtering for nonpositive limits, and inclusion
of missing, invalid, or offset-aware heartbeat values. Missing hashes are always
stale. The returned candidates are not yet schema-validated discovery responses.
`cleanup_stale` consumes opaque evidence and compares every observed hash field
before removing registry/role memberships and recording `status=stale` and
`stale_at`. A newer heartbeat or registration prevents cleanup; no retry is made
against a fresh record. Cleanup preserves card data. Tests cover microsecond
cutoffs, calendar boundaries, both kinds of concurrent update, missing hashes,
and index-type failures before mutation. Scanning is not a transaction across
all agents; full AgentCard validation and the enriched discovery response are
still pending.

`AgentCard` now validates and normalizes the card schema, including capabilities,
skills, extensions, interfaces, providers, signatures, legacy authentication,
and advertised security schemes/OAuth flows. It provides both legacy snake_case
storage with nulls and camelCase wire output omitting optional model nulls.
Arbitrary extension parameter dictionaries retain their contents. Tests compare
355 captured Python cases; parsing a signature or security scheme does not
verify it or establish trust.

Registry `register_card` and `get_card` now use that model. `discover` returns the
legacy enriched response (including snake_case capabilities), omits invalid
cards, and optionally performs conditional stale cleanup. `discover_by_role`
preserves the existing role-index gate and response filtering. The Python
behavior for a plain name is preserved: discovery uses that name as the role,
even when a separate role is stored. Cleanup errors are surfaced instead of
silently swallowed. Integration tests cover response shape, filtering, card
validation, metadata fallbacks, and cleanup. Authentication and HTTP routing
are still required before exposing these operations.

The broker also publishes inter-agent `message.sent` payloads using the legacy
Message dump (snake_case fields and optional nulls). `publish_status_update`
accepts a protocol status and retains its supplied timestamp separately from the
publication clock; the existing lifecycle helper delegates to this method.
Sixty payloads captured from the Python broker methods match real Redis
publication on global and event-specific channels. These events still do not
prove recipient processing, authorize agent names, or run proactive-rule hooks.
Production dispatch and worker stream integration remain pending.

`rules` ports the proactive engine's pure event filters and threshold predicates.
It preserves empty-filter behavior, AND conditions, list alternatives, missing
values, recursive Python-style equality, and exact comparisons between large
integers and integral floating-point values. Invalid non-object filters return a
redacted error where Python would fail. The threshold parser preserves the
existing equality/inequality string comparisons and non-healthy fallback; it
does not execute expressions. It reuses the existing Python-style value renderer.
Tests match 441 filter and 64 threshold cases captured from the Python methods.
The rule repository, cron scheduling, durable cooldowns, audit records, tenant
checks, and task dispatch are still required before attaching the engine to
broker events.

`routing` now implements the shared orchestration policy's complexity scoring,
model-tier guardrails, and required worker-runtime enrichment. Scoring thresholds
are explicit configuration with the same defaults as Python. Unicode prompt
lengths count characters, not UTF-8 bytes. Top-level metadata masks nested
routing values even when null, and maximum-tier restrictions take precedence
when limits conflict. Persistent task classes add `persistent` while retaining
caller capabilities. Tests compare 322 captured Python cases and check custom
scoring limits. Model/selector resolution, personality maps, complete routing
metadata, scheduled dispatch preparation, and actual task creation remain
outstanding. These decisions are routing hints, not authorization checks.

Routing `Config::select` now resolves explicit models, personality models, and
optional automatic tier models, in that order. It derives worker targets,
retains legacy selector aliases and reasoning qualifiers, and enriches routing
metadata without overwriting fields Python preserves with `setdefault`.
Configuration maps are explicit; personality-map keys must already be normalized
to lowercase. Startup environment parsing remains pending. Tests match 156
complete Python routing outputs and 38 model-reference cases. Invalid non-object
routing metadata is rejected, except supported string-key pair arrays matching
Python dictionary conversion. Non-string pair keys are not supported.

Target metadata is carried as supplied for compatibility; a routing decision is
not an authorization result. Consumers must validate and authorize the target
before dispatch. This selection layer is not yet connected to task creation or
worker notification, and does not resolve the pending identity/TLS/database
boundary.

`dispatch::prepare` now converts cron, manual, and proactive-rule job templates
into the legacy bridge's task-creation arguments and a routing decision. It
applies title/prompt fallbacks, string normalization, priority coercion, scheduler
metadata, and the shared routing policy. Priority strings accept Unicode 15
decimal digits and valid underscore separators, with Python's default 4300-digit
limit; floating-point JSON priorities fall back to zero as in Python.

Tests match 155 captures from the Python dispatcher before its creation call.
Existing metadata fields, including tenant/user fields, retain Python's
`setdefault` behavior. They are untrusted metadata: authenticated tenant/user
context must be checked separately before a task is committed. Preparation does
not create a task, reserve a run, audit a decision, or notify a worker. Those
execution steps and startup routing configuration remain unfinished.

Routing configuration now has `Config::from_env` and an injectable
`Config::from_lookup` loader for the existing `A2A_ROUTING_*` and
`A2A_PERSONALITY_*` settings. It normalizes personality keys, trims model names,
applies legacy boolean/default behavior, and returns diagnostics containing
setting names only. Decimal score conversion shares the dispatch parser.
Thresholds outside i64 saturate, which preserves comparisons with the bounded
complexity score. Malformed maps fall back to empty maps as in Python. Native
JSON limits also reject duplicate raw keys and oversized maps; normalized-key
collisions still follow input order as Python does.

Forty-nine captured Python snapshots and native edge tests pass, together with
dispatch/routing regressions. The loader is ready for service startup integration;
the candidate server still does not expose the task-dispatch path.

`workers::notification_eligibility` implements notify-time routing over explicit
worker/task snapshots. It preserves busy and target filters, workspace checks,
clone bootstrap exceptions, persistent-worker exceptions, and literal required
capability matching. If workspace ownership is needed but not supplied, it
returns `NeedsOwnershipLookup`; callers must resolve that through authoritative
storage. Claim-time capability normalization is a separate helper and expands
persistent-workspace aliases while retaining first-occurrence order.

Tests compare 182 Python notification decisions and 12 normalization cases,
plus an explicit unknown-ownership check. This does not authenticate a worker,
perform a durable claim, or deliver a notification. The connected-worker
registry, ownership lookup, persona permission enrichment, and integration with
the stream hub remain outstanding.

`workers::ConnectedRegistry` now joins connected-worker state, notification
eligibility, and the SSE hub. Registrations, heartbeat timestamps, busy/current
task state, and workspace lists are held locally. Connection handles carry a
generation so old callbacks cannot update or remove a replacement connection.
Reconnect replaces live subscriptions while preserving the worker's epoch and
replay window. Dropping a stream removes its matching connection; explicit
`remove` also discards replay. Retained worker epochs count toward the configured
hub limit until explicit removal.

Notification ownership callbacks run outside registry locks. Before publication,
the registry rechecks connection generation, busy state, and routing eligibility.
Unknown or failed ownership never grants delivery. Notifications use unsequenced
`task_available`; progress uses retained, sequenced `progress`. A returned worker
ID means its queue accepted the notification, not that it claimed or executed it.
An error may follow earlier successful deliveries; callers must not infer rollback.
Stream cleanup guards now compose, preserving both hub and registry cleanup.
Socket tests cover delivery, reconnect epochs, stale handles, ownership lookup
reentrancy, busy-state changes, and cleanup. Heartbeats are not persisted yet;
claim release, persona permission enrichment, cross-replica delivery, and
production authenticated endpoints remain outstanding.

Connected-worker notification now requires a `ScopedTask`, produced by
`workers::scope_task`. A requested personality is resolved through a supplied
profile lookup using explicit authenticated tenant context, rather than a tenant
copied from task metadata. The lookup implementation must enforce visibility of
tenant/shared profiles. Missing, unavailable, or malformed requested profiles
return errors instead of Python's unscoped fallback. There is no production
PostgreSQL profile adapter yet.

Profile columns accept SQL NULL (unrestricted), string arrays, or JSON-encoded
string arrays. Empty arrays remain empty allow-lists. JSON-encoded `null` and
other malformed column types are rejected. Valid restrictions replace the task's
`persona_scoping` in a copy; an entirely unrestricted profile preserves the input
as Python does. Sixty-four Python cases verify payload compatibility; failure
cases verify no scoped value is produced, and a socket test verifies authoritative
restrictions reach the worker. This is preparation and delivery of restrictions,
not proof of authenticated identity or worker-side enforcement.

`retry::Policy` now prepares transient-failure retry plans using the existing
`CODETETHER_TRANSIENT_RETRY_MAX_ATTEMPTS` setting and error-pattern precedence.
Plans advance the retry counter, preserve other metadata, summarize the error,
and select a resumable session in the existing order: explicit resume pointer,
worker session, then recorded session, skipping derived `task-*` IDs. Backoff
starts at 30 seconds and caps at 600 seconds. Integer counters retain precision
beyond machine integer range. Nonfinite counters return an error.

Tests compare 220 Python cases plus backoff and invalid-counter boundaries.
A plan is not an executed retry. Before applying it, the persistence layer must
atomically verify the worker owns the same running task and metadata snapshot,
clear the claim, and schedule the next eligible time. That PostgreSQL transition,
release-session persistence, and completion hooks remain outstanding.

Worker release now has a request model preserving session IDs, results, errors,
and arbitrary diagnostics, with unknown request fields ignored as in Python.
`workers::plan_release` binds the request to a durable task snapshot and checks
worker ownership plus running/working state. It preserves an existing session
with transcript rows by recording the new ID as `worker_session_id`, then runs
the retry policy against that updated metadata. The plan retains the original
worker, status, and metadata for a future conditional commit.

Tests match 94 Python model/session cases and cover ownership/task mismatches,
transcript lookup failure, and retry using the new worker session while retaining
the transcript. Release planning accepts only completed/failed/cancelled terminal
reports and fails on malformed session metadata or failed transcript lookup,
rather than silently continuing. Plans have no side effects. They still require
authenticated tenant context, transactional transcript revalidation and commit,
claim release, and completion hooks. Original result/error fields in the plan
are reports for audit/hooks; a retry transition must clear the stored task error
as specified by the Python path.

Timestamp arithmetic now has an explicit UTC-normalizing comparison that treats
naive database timestamps as UTC. Strict naive-only comparisons retain their
previous behavior. `workers::worker_recent` checks fetched worker rows using
active status, last-seen/heartbeat fallback, and the inclusive age cutoff.
Malformed or absent rows are not considered recent. `rules::cooldown_active`
uses the strict elapsed-time cutoff from Python, including future timestamps
and disabled nonpositive cooldowns. Eighty-four captured Python cases and
microsecond tests verify these decisions; timestamp and registry regressions
also pass. These helpers do not fetch workers or reserve rule execution.
Freshness must be read from authoritative storage, and cooldown checking and
updating must be part of the eventual trigger transaction.

`execution::AgentTask` now represents the agent bridge's execution record,
separately from protocol tasks. It converts database rows, emits legacy UI and
persistence payloads, retains requested/used model and session fields, and
applies the bridge's timestamp-preserving status updates and pending/assigned
cancellation rule. Unlike the Python row converter, it retains `worker_id`
instead of discarding durable ownership. This retention does not itself validate
or authorize a worker claim. Field types remain permissive where the Python
dataclass is permissive; the adapter validates identifiers, statuses, and dates.

`from_prepared` connects scheduled preparation to a new execution record after
a caller-supplied workspace-existence check. Global tasks retain null workspace
storage, and pending-registration tasks do not require an existing workspace.
`notification_value` emits the scheduled worker payload and required
capabilities. Tests compare 148 captured Python cases (with the documented
ownership correction) and exercise preparation, workspace checks, notifications,
and timestamp idempotency. Records and updates are not persisted by this module;
authorized transactional storage and post-commit delivery remain necessary.

Connected-worker registrations and `ScopedTask` values now carry an explicit
tenant binding supplied from authenticated context. A binding is required even
when no personality is requested. Notifications, ownership callbacks, registry
snapshots, and permanent removal use that binding rather than any `tenant_id`
in payload metadata. Global/pending workspaces do not bypass tenant isolation.
Worker-ID tenant bindings survive disconnect for as long as the replay epoch is
retained; attempting to reconnect that ID as another tenant fails. Permanent
removal requires the bound tenant and discards both binding and replay state.
Tests cover forged metadata, cross-tenant targets, tenant-scoped reads/removal,
and replay reuse after disconnect. The registration caller must still verify
worker identity and authority to use the supplied tenant/worker ID; no production
identity adapter is wired yet. Tenantless system-worker policy remains explicit
future work rather than an implicit all-tenant fallback.

`migrations` provides numbered SQL discovery and startup sequencing behind a
`Session` adapter contract. `postgres::migrations::Database` implements it through
native PostgreSQL wire messages on a dedicated Unix socket connection. The binary
runs it before listening. Database integration tests verify fresh initialization,
repeat-run skipping, atomic rollback, lock release, and startup failure behavior.

Run the native transport and binary integration tests with:

```sh
cargo test --manifest-path rust-api/Cargo.toml --test postgres_wire -- --ignored
```

Run the real PostgreSQL schema integration test with:

```sh
cargo test --manifest-path rust-api/Cargo.toml --test postgres_schema -- --ignored
```

It requires Docker and an already-present `postgres:16-alpine` image. The test
creates a disposable container with no networking or published ports, uses a
memory-backed data directory, and removes it on exit. It verifies base-schema
reruns, preservation of a task through a legacy column rename, all current
numbered migrations, and initialization after those migrations. It never reads
`DATABASE_URL`. This tests the SQL via `psql`, not a production Rust adapter.

`cron` prepares Kubernetes CronJob JSON with the legacy stable naming convention,
trigger settings, labels, concurrency policy, and environment overrides. It does
not send requests to Kubernetes. Resource JSON contains the configured internal
trigger credential and must not be logged. Namespace authorization, cluster
reconciliation, and authentication of trigger requests remain separate work.

Cron reconciliation now sequences namespace checks, reads, patches, creation,
and idempotent deletion through a `Cluster` adapter. A missing object after a
patch attempt triggers creation; other failures stop without retry. Tests use a
recording adapter. The authenticated Kubernetes transport and scheduler database
integration are still unimplemented, so this is not an active scheduler.

`conversations::prepare_resume` prepares a routed continuation task and, when a
prompt is supplied, matching database/cache user-message representations and a
local-agent payload. The caller supplies message IDs and a timestamp. This is
separate from OAuth sessions and performs no writes or agent requests; callers
must authorize the workspace/session and commit the prepared data.

`conversations::access` authorizes workspace recovery bindings through the
identity verifier and real OPA client. It requires `sessions:write` before the
workspace lookup, an exact recorded tenant match, and a second scoped decision
before returning a nonempty path. A binding is request-scoped and does not prove
that an arbitrary session ID belongs to that workspace. Production identity and
workspace-storage adapters are still required.

An authorized workspace binding can now resolve a request-scoped session binding.
The resolver receives the authenticated tenant, workspace, and requested session
ID. Returned IDs and ownership are checked before a binding is released. Legacy
sessions without a tenant column are accepted only through a matching recorded
workspace; conflicting explicit tenant ownership is rejected.

`conversations::history` reads the legacy Redis worker-message cache and projects
canonical database messages into the UI format. Both operations require a
verified session binding. Embedded foreign session IDs are rejected, cache
misses remain distinct from failures, and Redis reads leave values and TTLs
unchanged. Database transport and the complete multi-source fallback sequence
are not yet connected.

`conversations::history::append` atomically appends to the shared worker-message
cache after the authoritative message write. It retains the existing worker ID,
uses the legacy persistent-key behavior, and retries only explicit compare-and-
set conflicts. Malformed history, foreign session IDs, oversized results, and
uncertain Redis outcomes are returned as errors. It does not commit PostgreSQL
messages or update a process-local cache.

`conversations::transcript` renders the standalone read-only transcript with
credential redaction and HTML escaping. It is presentation code only: callers
must verify link signatures, expiry, and task/session access before loading data,
and supply the original private-cache and browser security headers on responses.

`conversations::local_agent` can resume an existing local agent over bounded
loopback HTTP using a verified session binding. It initializes before sending,
encodes path/query values, and retries a model-bearing prompt once without the
model after HTTP 422. Other errors and uncertain writes stop. Callers must obtain
the endpoint from the authorized workspace registry and update active-session
state only after success. This client does not launch replacement agents.

The current agent requires bearer authentication for session requests. Configure
`LocalAgent::with_bearer` with a service credential; `ResumeEndpoint::local_bearer`
supplies it for the native HTTP resume path. Missing credentials stop local resume
before prompt persistence or network calls. Credentials are explicit, validated,
and never copied from inbound user headers or read from ambient environment.

The local-agent client also reads message history through bounded GET requests.
It uses the verified session/workspace association, checks returned session IDs,
and keeps transport/status/invalid-history errors distinct from an empty list.
No session initialization or prompt submission occurs during history retrieval.

`conversations::local_files` reads the legacy `.codetether/state/session` fallback
using a verified session binding. Linux x86-64/AArch64 use held directory file
descriptors through `/proc/self/fd`, with no-follow opens for each state component,
regular-file checks, bounded reads, and session-ID validation. Other platforms
currently return `UnsupportedPlatform`; portable equivalents remain to be added.

`conversations::history_reader` combines the sources in legacy precedence order:
Redis, process memory, running agent, local file, database. It requires a verified
session binding and an explicit database callback. Successful empty agent reads
stop fallback; cache/file misses continue. Source failures remain available as
redacted diagnostics, and a failed final database read is not reported as empty
history. The production database callback and route wiring are still pending.

History callers can use `authorize_history_workspace` with `sessions:read`;
the resulting session binding is read-only. Cache append and local-agent resume
check mutation permission before any I/O. `authorize_workspace` retains the
`sessions:write` recovery behavior. Both paths enforce recorded tenant ownership.

`conversations::memory::MemoryHistory` provides the process-local history cache
with verified tenant/workspace/session keys, read-only snapshots, and authorized
replace/append/remove operations. Session count and serialized-message bytes are
bounded; rejected updates preserve prior state. Snapshots can feed the history
reader's memory input. The serialized-byte limit is not an exact heap-use limit.

`conversations::message_write` prepares bound parameters for the native message
upsert. The SQL rechecks and locks session/workspace ownership and refuses an
ID conflict belonging to another session. Zero returned rows means no authorized
write. A production adapter must bind parameters, check the result, commit, and
only then update caches; that adapter remains unimplemented.

`conversations::message_read` prepares a scoped PostgreSQL history query and
decodes its result through the message-record codec. The query reports current
authorization separately from the message array, preserving the distinction
between empty history and revoked access. A production database executor is
still required; the SQL is currently verified using isolated PostgreSQL tests.

Session bindings retain read and write permissions separately. A write-scoped
API key must also pass `sessions:read` policy evaluation to read history. Every
history entry point checks this capability before accessing a source, including
the database parameter builder and the combined fallback reader.

Message write plans expose immutable parameters and consume themselves on
`commit`. The database adapter must confirm COMMIT and return exactly the expected
message ID before the publication callback runs. Denial, malformed results, and
unknown commit outcomes never publish or retry. Publication failure is returned
separately from database success so callers can repair caches without repeating
the write. The production database adapter and endpoint wiring remain pending.

`conversations::worker_message::content` projects worker-sync message content:
explicit text, concatenated parts, then `info.content`, while suppressing embedded
worker registry data. Python-captured fixtures cover 17 cases. Structured fallback
text uses ASCII escapes, Python-style separators, and normalized numeric text.
An additional 530 Python-captured numeric cases cover exponent formatting,
negative zero, large integers, subnormals, and overflow. Production worker-sync
endpoint wiring remains pending.

Worker message records now normalize role, model, timestamps, cost, tokens, and
tool calls. `worker_message::prepare` checks a writable session binding and
embedded session IDs before creating the database write plan. The worker-specific
epoch conversion preserves its positive-only millisecond threshold. Twenty-nine
Python-captured record cases and OPA-backed preparation checks pass. Production
worker identity/ownership checks, billing, and sync route wiring remain required.
Malformed timestamp strings are rejected by write preparation rather than silently
replaced with the current time as in Python.

`conversations::worker_sync` adds a request-scoped sync permit: a verified worker
identity must match the claimed worker, session tenant, and authoritative workspace
assignment. Its prepared write uses SQL that rechecks and locks session, workspace,
and worker ownership, including the current worker assignment and worker tenant.
Production credential verification and assignment lookup adapters are still
required; the connected-worker cache is not an ownership authority.

Worker sync permits can prepare bounded batches before performing any I/O.
Batch commits preserve input order, stop on the first failed or uncertain write,
and publish the complete snapshot only when every write is confirmed. Failure
reports the confirmed prefix length; this is not an atomic transaction and must
not be reported as rollback or blindly retried. Cache publication failures remain
distinct from durable success. Empty batches can publish an empty snapshot.

`Permit::publish_snapshot` is the Redis callback for a successful batch commit.
It writes the legacy worker ID/timestamp/messages payload, clears any prior TTL,
and validates session ownership fields and size before replacing the cache.
The worker ID comes from the authorization permit. Redis failure is returned
without retry; concurrent full snapshots retain the legacy last-writer behavior.

`Permit::synchronize` connects full-batch validation, durable writes, and both
optional history caches. It attempts memory and Redis independently only after
all writes commit, returning each cache result separately from the committed
message count. A cache error does not authorize retrying the database writes.
Transport authentication, the production database adapter, and billing remain
unwired; this operation is not yet a live replacement for the Python endpoint.

`billing::TokenCounts` normalizes legacy token aliases and nested cache counts,
with nonnegative PostgreSQL INTEGER bounds and a wide aggregate total.
`worker_message::usage` selects assistant usage and splits provider/model names
using the existing sync rules. Neither component charges balances or reports to
Stripe; authoritative, idempotent usage persistence remains to be implemented.

`billing::budget` wraps the existing `check_token_budget` database function and
decodes decisions without floating-point conversion of money. Missing tenants
are denied; malformed results and database failures return errors rather than
permission to spend. Callers must supply an authorized tenant and treat errors
as unavailable. A successful check is not a reservation or charge. Production
database execution and route integration remain pending.

`billing::usage` sequences a tenant-locked transaction for message usage:
authorize ownership, look up prior usage, charge only when absent, then confirm
commit. Identical replays reuse the prior receipt; changed counts/model under
the same key return a conflict. Unknown commit outcomes are explicit and never
retried automatically. This is an adapter contract, not a production duplicate-
charge guarantee: all charging paths must adopt the locking protocol, and legacy
duplicate rows require reconciliation before cutover.

The usage protocol now includes ownership-lock and existing-usage SQL plus a
strict row decoder. Lookup is a separate command after locking under READ
COMMITTED, and returns up to two rows so legacy duplicates cannot be silently
accepted. Replays preserve the historical usage ID and charge amount but report
the current balance and limit status, since the ledger does not store the
original post-charge balance. Production transaction execution remains pending.

`billing::usage::sql` now connects the recording protocol to those statements
on a dedicated connection. It binds message-level usage to the existing charge
function, rolls back pre-commit failures, and discards uncertain commit sessions.
The connection trait still requires a production PostgreSQL transport; tests
currently verify command order and binding through a controlled connection.
User/task-level charging is outside this message-specific adapter.

`Permit::synchronize_with_usage` connects successful worker sync to an idempotent
usage recorder. It takes tenant/session IDs from the permit, skips non-billable
messages, and returns a separate billing result for each input. Invalid counts
or recording errors do not undo persisted history; a failed history write never
invokes billing. The production recorder and endpoint still need wiring.

`worker_sync_http` parses bounded worker/message JSON and formats sync results.
It preserves the success body (`success`, `messages_count`), exposes cache/usage
error counts in response headers, and distinguishes partial or uncertain writes
from success. The router must authenticate and match the body worker ID against
the authorized permit. These contracts are not yet registered in `app::handle`.

The sync HTTP handler now invokes the complete sync/usage operation with an
existing permit. It accepts current `workspaces` and legacy `codebases` routes,
decodes each identifier once, and checks URL scope, method, JSON media type, and
body worker before storage access. It still requires the caller to authenticate
and resolve the permit; `app::handle` does not yet enable this route.

`session_write` prepares canonical session metadata under a writable workspace
binding. Its SQL verifies current workspace ownership and refuses cross-workspace
ID collisions. Updates preserve the original directory/project/creation time,
replace title/version/summary, and adopt legacy missing tenant IDs only inside
the verified workspace. Worker assignment checks and session-list sync wiring
remain required before this plan can handle worker uploads.

`worker_sync::authorize_workspace` now creates a workspace-level worker permit
without requiring a pre-existing session. Its session preparation normalizes
worker timestamp aliases and selects SQL that rechecks the worker assignment
and worker tenant. Session-list batch commit, cache publication, and the live
endpoint remain pending.

`session_read` provides a scoped PostgreSQL session-list query and decoder.
Read permission is required, missing/foreign workspace access is distinct from
an empty list, and each decoded row is checked against the workspace and tenant.
Legacy null-tenant sessions remain readable through their verified workspace.
The production query executor and listing route are still required.

`session_cache::read` retrieves worker-synced session lists under a readable
workspace binding. It preserves the snapshot timestamp and cache TTL, treats
empty snapshots as misses, and rejects malformed records or explicit foreign
scope. Durable-list merging, filtering, pagination, and full source fallback
remain to be connected for the session-list route.

`session_page` now implements the list endpoint's search fields, summary search,
limit clamping, offsets, stable descending sort, and pagination envelope. Numeric
sorts preserve integer precision when compared with float timestamps. Mixed text
and numeric sort keys are rejected, matching Python's failed comparison rather
than inventing an ordering. Merging sources and wiring the listing route remain.

`session_merge` now combines already-authorized worker and durable records:
worker fields override stored fields, summary objects merge shallowly, and
database-only sessions remain in the result. Ten Python-derived fixtures cover
duplicates, empty sources, field precedence, and timestamp ordering. This uses
the existing extended ISO timestamp parser; uncommon Python-only date syntax is
not yet covered. The source-selection pipeline and listing route remain pending.

`session_listing` now connects source selection, durable merge, and pagination.
It uses the concrete Redis reader, a supplied memory snapshot, optional agent/
local readers, and a database callback. A successful empty agent list stops
fallback; an unavailable database can degrade a valid source list, but an explicit
database denial never returns cached data. Concrete agent/local list readers,
production database execution, and HTTP routing are still required.

`LocalAgent` now implements the session-list reader using a bounded loopback
`GET /session?directory=...` request. It requires workspace read permission,
validates returned session IDs and scope, and preserves successful empty lists.
The endpoint must still come from the authorized workspace's agent registry.
`LocalFiles` now implements the local-file list reader as well. It reads legacy
session summaries through held directory descriptors, skips malformed JSON
files, validates original scope before projecting public fields, and limits a
scan to 4,096 entries and 1 MiB of aggregate file contents. Symlinks, unsafe
file types, and scope violations fail the source so the listing pipeline can
fall back to the database. This reader supports Linux x86_64 and AArch64;
the production listing route remains pending.

`session_sync::run` now commits a validated session-list batch and publishes the
legacy Redis workspace-session snapshot only after all writes succeed. Partial
or unknown commit failures report the confirmed prefix and leave the cache
untouched. Redis errors remain separate from durable success. Empty snapshots
do not delete durable sessions. The in-memory session-list cache and HTTP route
are still pending.

`session_listing_http::handle` connects an already-authorized workspace to the
listing pipeline for `GET /v1/agent/workspaces/{id}/sessions` and its codebases
alias. It checks the route against the binding before source access, decodes
form query parameters, defaults to 50 rows, clamps limits to 1–200 and offsets
to zero, and returns the existing pagination envelope. Query integer parsing
currently accepts signed 64-bit integers. Responses disable caching and report
degraded sources with a count header. The production router still needs the
verified identity/workspace resolver and database transport before this replaces
Python's live handler.

`session_sync_http::handle` now connects worker session snapshots to the
assignment-scoped persistence pipeline. It accepts the workspace and codebase
`/sessions/sync` routes, requires the payload worker to match the verified
permit, and bounds JSON requests and session counts before persistence.
Success retains `{success, sessions_count}`. A partial failure reports confirmed
commits and whether the next commit's outcome is unknown; it does not retry or
publish an incomplete snapshot. Redis publication failures are reported through
a cache-error count header after durable success. This handler still requires
production authentication, assignment resolution, and database wiring.

`session_memory::MemorySessions` supplies the process-local session snapshot
fallback. It partitions entries by tenant and workspace and bounds workspace
count, total bytes, per-snapshot bytes, and session count. Reads require read
permission; replacements require write permission and validate embedded scope.
The sync pipeline publishes to memory and Redis independently only after all
session commits succeed. Empty snapshots remove memory entries and free
capacity. A memory publication failure does not undo durable writes or prevent
Redis publication; the HTTP cache-error header counts both cache outcomes.

The history fallback now also reads directly from `MemoryHistory` with the
verified session binding, rather than accepting a caller-supplied message slice.
Tenant, workspace, and session selection therefore happen inside the cache.
The authorization integration test checks that two workspaces sharing a session
ID receive only their own messages, and that a read-only binding can read data
seeded through a separately authorized writer without acquiring write access.

`history_http::handle` connects the authorized history fallback to the workspace
and codebase `GET /sessions/{session}/messages` routes. It verifies both resource
IDs, requires read permission, defaults to 100 messages, and accepts limits from
0 through 4,096. Negative or larger limits return 422 instead of Python's
unbounded/negative slicing behavior. Successful responses retain existing
history fields and disable caching. Exhausted source failures return a redacted
503, rather than a successful empty history. Production registration still
requires the verified session resolver and database transport.

Session-details reads are available through `LocalAgent::details` and
`local_files::details`. Both require an authorized session read binding and
validate explicit tenant/workspace fields. The agent request is an encoded
`GET /session/{id}?directory=...`; a response must contain the expected ID.
Legacy files may omit their ID, in which case the authorized filename identifies
them without altering the returned object. Both reject foreign embedded
messages. Local history now uses the same scope-checked file reader. The
session-details fallback coordinator and production endpoint are not yet wired.

`session_details` now joins the agent and local-file readers to a scoped durable
fallback. Its SQL selects one verified session within its workspace and tenant;
the decoder rejects mismatched IDs, scope, and multiple rows. A successful
empty database result is distinct from a denied or unavailable database. The
fallback preserves the source's public session object and records degraded
sources without returning raw errors. It still needs HTTP registration and the
production identity/database adapters.

`session_details_http::handle` now connects that fallback to the exact workspace
and codebase `GET /sessions/{session}` routes. Both route IDs must match the
verified session binding before any source access. It returns the existing
session object on success, 404 for missing data, 403 for denied ownership, and a
redacted 503 for unavailable or malformed storage responses. Detail responses
are marked `no-store`. This completes the HTTP adapter; registration with the
production identity resolver and database connection remains pending.

`resume_local::run` connects resume preparation to durable prompt storage,
cache publication, and the local agent's init/message exchange. It requires a
write-authorized session and matching request IDs. A supplied prompt must commit
before cache updates or agent requests; uncertain commits stop the sequence.
Cache errors remain visible but do not undo persistence or prevent the agent
exchange. Agent failures carry whether the prompt commit was confirmed.
The generated-ID wrapper supplies message/part IDs; the explicit-ID entry point
remains for deterministic tests. The caller selects the authorized agent
endpoint, and resume persists active-session state after agent success. Remote
task submission, on-demand startup, monitoring events, and the production resume
HTTP route remain to be connected.

`ids::Uuid` now generates UUID v4 identifiers from Unix OS entropy and exposes
Python-compatible compact and hyphenated representations. It propagates entropy
failures; non-Unix platforms currently return `Unsupported`. The local resume
`run_with_generated_ids` entry point authorizes first, generates `msg_`/`prt_`
identifiers only for supplied prompts, and then runs the persistence/agent
sequence. Tests cover fixed version/variant bits, entropy failures, OS generation,
and generated IDs reaching the scoped message write.

Local resume now persists the active session after the agent exchange succeeds.
`active_session::activate` updates the workspace only if its tenant and the
session's workspace/tenant still match the verified binding; legacy null session
tenants remain supported. Failed prompt writes and failed agent exchanges never
reach this update. An activation error is a separate failure stage because the
agent may already have completed its work. The database adapter must return only
a confirmed commit; production database transport remains unresolved.

`resume_local_http::handle` now wraps the local branch at the workspace/codebase
`POST /sessions/{session}/resume` path. It validates route scope, write permission,
JSON content type, bounded body size, and the legacy nullable request fields
before generating IDs or performing I/O. Success preserves the local resume
response. Failures report confirmed prompt persistence, confirmed agent
completion, uncertain outcome, and cache-error count without raw backend errors.
The production dispatcher must still select local versus remote/on-demand resume
from the authorized workspace record; this handler does not perform that choice.

`resume_task` now prepares a creation-only durable execution task from an
authorized session resume. It verifies the prepared workspace/session metadata;
SQL rechecks the workspace tenant, session ownership, and a current worker in
the same tenant. Task ID collisions never update existing tasks. Publication
runs only after one matching ID and confirmed commit, and publication failure
remains separate from successful task creation. This is the persistence step;
remote resume orchestration and concrete worker notification remain pending.

`resume_remote::run` now sequences native IDs, optional prompt persistence,
creation of a pending resume task, and post-commit publication. It shares the
prompt/cache step with local resume. Task preparation happens before prompt
storage, and a failed prompt commit prevents task creation. If a task commit is
uncertain, the failure retains its generated task ID and the confirmed prompt
state. A publication failure remains separate from the durable task result.
The worker publication callback and production branch selection still require
runtime wiring; no remote HTTP route has been registered yet.

`resume_remote::run_connected` now publishes committed resume tasks through
`resume_notify::Notifier` and the existing connected-worker registry. The adapter
checks task/session scope, loads persona restrictions in the verified tenant,
and applies worker targeting, capabilities, and ownership filtering. Publication
means queued SSE delivery, not worker acknowledgement or task completion.
Profile and ownership lookups must still use authoritative runtime storage;
production worker authentication and registration remain required.

`resume_remote_http::handle` now connects the remote HTTP branch to native ID
creation, prompt/task persistence, and scoped SSE notification. Local and remote
branches share `resume_request` validation. A committed task retains a successful
queued response when notification fails, with an explicit notification-error
header; an uncertain task commit returns its task ID and confirmed prompt state.
The production router still must select the branch from authoritative workspace
state and provide real identity, persistence, and worker registrations.

`resume_target::resolve` now reads resume-target state from scoped workspace and
session storage. It chooses remote worker before local agent port, then on-demand
startup, matching the existing precedence. It verifies the worker's tenant,
rejects malformed ports, and requires the path to match the authorized workspace
binding. Missing storage rows and changed scope do not become implicit startup.
The selector still requires a production database adapter and dispatcher wiring.

The unconnected creation/initial-prompt helpers have been removed. The existing
Rust worker owns those operations through
its task/session protocol. See [the protocol boundary](../docs/rust-agent-protocol-boundary.md)
for verified contracts, migration direction, and the remaining cutover tests.

Native task creation now notifies eligible connected workspace owners after
commit using the existing `task_available` event. Notification and publication
failures are reported separately from successful persistence; see
[the worker contract](../docs/rust-worker-execution.md#task-submission-notifications).
This is exercised through the shared runtime, not yet activated by the probe CLI.

The shared runtime's `handle_outgoing` entry point now serves the existing worker
SSE endpoint (`/v1/worker/tasks/stream`). Durable worker registration controls
subscription and is rechecked before delivery. The integration test connects
over HTTP, submits a task, and receives its notification over that socket;
additional checks cover registration revocation and replay preservation.
