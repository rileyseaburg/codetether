# Protocol upgrade targets

Verified against official released specifications on 2026-11-22. These are
migration targets, not claims about current runtime compliance.

| Protocol | Target | Current evidence |
| --- | --- | --- |
| A2A | Specification 1.0.0, wire version `1.0` | Rust API card schema still defaults to `0.3`; agent RPC dispatch inspected uses legacy method names |
| MCP | `2026-07-28` | No complete current-revision MCP endpoint established in the Rust API audit |
| CodeTether worker | Existing task/claim/session contract | Resume task and scoped notification adapters exist; full production wiring remains open |

## A2A upgrade

Use the [released specification](https://a2a-protocol.org/v1.0.0/specification/),
including its migration appendix. Implement current wire models and operations,
version selection, discovery, error handling, task lifecycle and streaming as a
coherent interface. The user authorized a clean cutover on 2026-11-22: do not build or retain a
legacy compatibility interface. Remove the old codecs and routes when current
callers switch. Test current-version and unsupported-version responses. The wire version uses major/minor, without the patch number.

A supplied context that cannot be accepted must be rejected rather than replaced.
Map the standard context to authorized durable conversation ownership. Verify
original-session execution, cancellation and result delivery across actual API
and worker processes before claiming continuity. Task IDs and context IDs serve
different purposes and must remain distinct.

## MCP upgrade

Use the [current changelog](https://modelcontextprotocol.io/specification/2026-07-28/changelog)
and [versioning rules](https://modelcontextprotocol.io/specification/2026-07-28/basic/versioning).
Implement per-request protocol/capability metadata, matching HTTP version
handling, discovery, and explicit unsupported-version responses. Current MCP
removes the legacy initialization handshake and protocol session identifier;
the clean cutover removes that older lifecycle instead of adding a compatibility path. Audit
subscriptions, multi-round-trip requests, authorization, and supported tools
against the current schemas. Advertise only implemented capabilities; protocol
sessions must not stand in for CodeTether conversation ownership.

## When to add a CodeTether extension

No new public protocol is justified by session continuation alone: first
implement standard A2A context semantics and the existing worker contract.
If a remaining requirement needs interoperable fields or guarantees unavailable
in those contracts, document the gap and define a versioned extension using the
standard negotiation mechanism. Specify schemas, identity/tenant binding,
errors, replay and retry rules, downgrade behavior, compatibility and executable
producer/consumer tests. Never silently downgrade a required continuity or
security guarantee. Do not advertise an extension before both ends implement it.

## Completion evidence

- Current-version wire fixtures and negative conformance tests.
- Old protocol routes and models removed; unsupported versions rejected explicitly.
- Interoperability through real agent and API processes, including tenant denial,
  missing context, cancellation, duplicate delivery and uncertain outcomes.
- Discovery accurately describes deployed capabilities and versions.
- Python protocol handlers removed after callers switch to verified Rust paths.

## Implementation progress

The new Rust message and content-part codecs implement A2A 1.0 roles, reference
task IDs, flattened content variants, explicit structured null data, binary
encoding, and ProtoJSON field aliases. Tests reject ambiguous content, malformed
binary data, unknown fields and duplicate aliases. This is a codec increment;
current-version task models, dispatch and production endpoint wiring are still
required. It does not establish complete A2A conformance.

A2A 1.0 artifact codecs now preserve output parts, metadata and extension IDs,
and reject empty artifacts and legacy content shapes. The task-state model uses
the current enum names and numeric values, with separate terminal and interrupted
classifications so requests for user input or authentication are not mistaken
for completed execution. Seven focused codec tests pass. Full task/status
serialization, streaming envelopes and dispatcher integration remain open.

Task/status codecs and all four current stream envelope variants are now
implemented: task, message, status update and artifact update. Stream parsing
requires exactly one event; status and artifact updates require task/context
identifiers. A dedicated protobuf timestamp type preserves nanoseconds,
normalizes offsets to UTC, and emits 0/3/6/9 fractional digits without changing
legacy database timestamp behavior. Nine focused tests pass, including date
boundaries and malformed envelopes. These models are not yet connected to a
live A2A 1.0 dispatcher; request models, version enforcement and runtime
integration remain required before old handlers can be removed.

Current request codecs now cover message submission, submission configuration,
push callback configuration, and task lookup. History limits retain the semantic
difference between omission and zero and accept exact ProtoJSON integer forms
without floating-point rounding. A version gate rejects absent/legacy versions
and ambiguous declarations while ignoring patch differences within 1.0. Twelve
focused tests pass. The router must supply all header/query version occurrences
and invoke this gate; these functions do not yet enforce a live endpoint.
Decoded tenant and callback fields are untrusted input, not authorization or
permission to contact a callback address. Authentication, scoped task services,
and callback validation remain runtime responsibilities.

A unary JSON-RPC dispatcher now connects the current codecs and version gate to
service operations for `SendMessage`, `GetTask`, and `CancelTask`. It requires
JSON POST requests, rejects old method names and unsupported versions, and calls
authorization before task operations. It emits the current send-result wrapper,
limits history to the requested newest entries, and rejects response task/context
mismatches or unfinished results returned for blocking sends. Unit tests use
recording services to verify ordering and failure behavior; they are not proof
of live identity or persistence. Real service adapters and HTTP registration,
streaming dispatch, listing and capability discovery still remain required.

Before wiring the unary dispatcher to the existing Redis task service, terminal
state handling was corrected. Cancellation now has a dedicated transaction
change and returns a distinct not-cancelable error for terminal tasks. Generic
status changes enforce the lifecycle transition table. Both decisions are made
against the snapshot used by the atomic compare-and-save operation, so a losing
completion/cancellation request cannot overwrite the winning terminal commit.
Real Redis tests cover every terminal state, concurrent cancellation/completion,
missing tasks, and event publication; task-event and RPC regressions also pass.
The current A2A service adapter still needs to map these repository results and
stored task records to the new wire model.

The unary dispatcher now has a `StoredServices` adapter for the existing durable
`TaskService`: task reads and cancellation perform resource authorization,
operate on storage, then convert to current A2A responses. Stored task/content
projection preserves IDs, metadata, artifacts and history, normalizes timestamps,
and rejects malformed or ambiguous stored content. It does not expose internal
worker/routing fields or add a legacy wire endpoint. Authentication/tenant
validation and submission remain explicit injected dependencies. The production
identity adapter and route registration are still required; this does not make
the migration runtime ready.

Validation: 18 focused codec/dispatcher tests and Clippy pass. A real Redis
integration test drives current-version JSON-RPC get/cancel requests through
`StoredServices`, checks denied requests leave storage unchanged, and verifies
the committed cancellation and repeated-cancellation error. Its request/resource
access checkers are test doubles; production identity verification is not proven
by this test.

`RequestPolicy` now connects current A2A method authorization to the repository's
OPA policies. Submission requires `tasks:execute`, reads require `tasks:read`,
and cancellation requires `tasks:write`. A supplied tenant must match the
verified identity; resource policy uses that same request-bound identity rather
than decoding or trusting request claims. Failed authorization clears any prior
binding, and resource checks cannot upgrade the authorized method permission.
The credential verifier and authoritative resource resolver remain explicit
production dependencies; OPA integration is not cryptographic verification.

The isolated OPA suite now also drives current A2A cancellation through this
policy adapter and real Redis storage: a foreign request tenant is denied with
no mutation, and an authorized editor cancellation commits. Viewer and scoped
API-key checks cover denied execution, foreign resources and attempted permission
upgrades. Identity and resource lookup fixtures remain synthetic; live Keycloak
or SPIFFE verification is still unproven. The suite and library Clippy pass.

`ListTasks` is now connected to the unary dispatcher and stored-task adapter.
Current request fields, limits, context/state/timestamp filters, artifact opt-in,
and history limits are supported. Resource checks precede filtering, counts and
pagination. Results sort by update timestamp descending with task-ID ties; the
cursor records that position and binds filter parameters. Every page rechecks
access, and cursors grant no authority. UTC timestamp comparisons retain
nanoseconds. The Redis repository currently scans its task set before paging;
an indexed retrieval path is still needed for scalable listing performance.

Validation: 19 focused protocol tests and library Clippy pass. A real Redis
integration test drives two listing pages through JSON-RPC and verifies that a
denied task is absent from both results and total size. Cursor tests cover equal
timestamps, fractional-second ordering, filter changes and invalid limits.
Production route registration and the broader migration remain unfinished.

Current A2A task subscriptions now connect committed task snapshots to the
bounded SSE transport. Subscription setup coordinates the initial snapshot and
live callbacks; callbacks reread committed state and recheck resource access.
Terminal snapshots close the stream, terminal tasks reject new subscriptions,
and access/storage failures emit a redacted error and close. A weak task-service
reference avoids a subscription ownership cycle. This adapter still needs
`SubscribeToTask` HTTP dispatch and production live-access construction.

Validation checkpoint before this streaming increment: the complete default
Rust suite passed 234 tests, with two explicitly ignored database tests (log:
`/tmp/codetether-rust-protocol-checkpoint.log`). After the increment, both task
stream tests and library Clippy pass. The new test uses real Redis and a TCP SSE
connection, verifies terminal and access-revocation closure, and checks that the
subscription does not retain the task service. The access verifier in this test
is synthetic, so live identity verification remains unproven.

`http_dispatch` now routes current `SubscribeToTask` requests to the committed
SSE subscription adapter while retaining unary dispatch. Both use one shared
HTTP/JSON-RPC/version decoder. Subscription parameters and method/tenant policy
are checked before opening a stream; the opener then performs live resource
checks. No new public transport or compatibility endpoint is introduced.
Production application registration and live identity construction remain open.

Validation: all three task-stream integration tests, six dispatcher tests and
library Clippy pass. The new integration test sends a real HTTP JSON-RPC request,
waits for subscription establishment, cancels the Redis-backed task, and reads
both current-version snapshots through connection close. Negative dispatcher
tests prove invalid versions/parameters and denied access do not open streams.
Its authentication fixture remains synthetic; the test demonstrates transport,
dispatch, storage and event integration rather than production token validation.

The superseded Rust root JSON-RPC request/response codecs, legacy task dispatcher
and snake-case task RPC projection have been deleted. Shared task-access traits
and broker storage encoding remain. The removed tests asserted the retired wire
contract; current tests cover request bounds, duplicate fields, numeric ID
preservation, authorization and real Redis operations. Original JSON captures
remain in the fixture directory as historical evidence, not active protocol
requirements. Live Python handlers still await the production Rust cutover.

Retirement validation: 21 current protocol tests, 20 Redis/broker/access tests,
and library Clippy pass. No remaining code references the removed root request,
response or task-RPC projection. This removes redundant migration code; it does
not claim that production Python has been replaced yet.

Current cancellation requests now use a typed `CancelTaskRequest`, including the
optional object-valued `metadata` defined by the
[A2A 1.0 schema](https://raw.githubusercontent.com/a2aproject/A2A/v1.0.0/specification/a2a.proto).
The dispatcher passes this context to the service after method/tenant
authorization. The durable adapter does not merge caller context into stored
task metadata or use it for permissions. Invalid metadata types fail before
authorization or mutation; omitted and null metadata are accepted.

Validation: 22 current-protocol unit tests and 17 OPA, Redis and HTTP event-stream
integration tests pass, as does library Clippy. The Redis cancellation test
includes forged tenant/role metadata and verifies denied requests leave the
task pending and successful cancellation preserves stored metadata.

The subscription now follows the task lifecycle event sequence in
[A2A 1.0 section 3.1.2](https://a2a-protocol.org/v1.0.0/specification/#312-send-streaming-message):
one initial task, followed by artifact/status updates rather than repeated full
task snapshots. New or changed artifacts are complete replacements; unchanged
artifacts are not repeated. Artifact events precede the terminal status event
that closes the stream. Removed or duplicate artifact IDs fail the stream because
the protocol cannot express a removal without leaving stale client state.
Resource access is rechecked before the initial snapshot and every live update.

Validation: 24 current-protocol unit tests and three real Redis/HTTP stream tests
pass. The latter assert a single task snapshot, typed status updates, committed
artifact delivery before terminal close, and withheld output after access
revocation. Library Clippy passes. Notifications remain process-local and are
triggered by task-service changes; cross-process artifact notifications and
`SendStreamingMessage` submission wiring remain unfinished.

`SendStreamingMessage` now dispatches through the shared request decoder and
submission service. It authorizes the streaming method before submission,
preserves request context and configuration, and requests immediate submission
because A2A defines `returnImmediately` as having no effect on streaming.
Direct agent replies produce exactly one message event and close. Task replies
open the durable lifecycle stream, rechecking access and the submitted context
against storage and applying the requested initial history limit.

Stream setup distinguishes new submissions from ordinary subscriptions: a task
that finishes between submission and stream setup returns its final snapshot and
closes; `SubscribeToTask` continues to reject already-terminal tasks. The opener
reloads committed storage instead of trusting a stale submission snapshot.

Validation: 25 current-protocol unit tests, four real Redis/HTTP stream tests,
and library Clippy pass. The HTTP submission test covers direct messages, live
tasks, completion before stream setup, history suppression and subscription
cleanup. Submission and identity fixtures are explicit test dependencies;
production execution, verified identity and application registration are still
required before replacing Python's live endpoint.

An owned `StreamPolicy` now supports authorization beyond the HTTP request's
lifetime. Construct it before submission/subscription using server-owned
credential, resource, OPA and role adapters. It authorizes the initiating
streaming method and binds the verified caller, tenant, authentication source
and supplied identity-provider/workload provenance. Each read revalidates
credentials and authoritative resource policy; roles and scopes remain live.
It never grants write/execute access and does not infer read permission from
permission to submit a task. The borrowed `RequestPolicy` remains suitable for
unary request checks.

The real OPA suite passes with checks for cross-thread ownership, missing read
scope, scope revocation, changed resource tenant, invalid credentials and
principal/provenance switching before resource lookup. Library Clippy passes.
These verifiers are test fixtures, not cryptographic implementations: production
credential verification and endpoint composition are still outstanding.

Task streams also recheck resource access immediately before each SSE frame is
written, including the initial snapshot, queued updates and idle keep-alives.
Denied or unavailable authorization closes the connection without draining
queued task data. This complements the existing checks before loading updates:
an event authorized at enqueue time is not automatically authorized at delivery.
The generic SSE transport supports composed delivery checks; streams without a
check retain their existing behavior. Idle revocation is checked at the next
keep-alive (15 seconds), not continuously.

Validation: all 56 library tests, four task-stream integration tests, four worker
stream tests and library Clippy pass. Coverage includes revocation after frames
are queued, denial before initial replay, composed checks, and delivery-time
revocation through real HTTP/Redis task streams.

`TaskUpdates` now consumes the existing `task.updated` Redis broker channel and
refreshes local task subscribers from their configured repository. Notification
status, finality, agent and tenant claims are ignored; storage determines the
event. Subscription establishment waits for the Redis acknowledgement. Invalid
notification IDs, missing records, idle waits and transport/storage failures
have distinct outcomes. Redis channels are global across databases, so a
notification can cause a redundant local refresh but cannot import another
database's task contents.

This supplies the receive adapter, not a durable event outbox. Runtime startup,
post-commit publishing, reconnect reconciliation and deletion notifications
still require integration. No automatic retry hides a disconnected subscriber,
and missing records do not fabricate a task status.

Validation: 21 broker, Redis lifecycle and HTTP task-stream tests pass, plus
library Clippy. Separate writer/reader task-service instances share Redis and
broker notifications without sharing local callbacks; the HTTP stream receives
the committed cancellation even when the notification claims a pending state.
Tests also cover forged completion, malformed notifications and missing tasks.

`TaskUpdates::subscribe_and_reconcile` now recovers current state after a broker
disconnect. It waits for the new Redis subscription acknowledgement before
reloading the unique task IDs with active local listeners. Notifications arriving
during those reads remain queued on the new connection. Recovery reads and
callbacks execute outside the listener-registry lock; dropped listeners are no
longer scanned and unrelated task records are not read. Missing tasks are counted
without inventing status events, and storage failures prevent reporting a
successfully reconciled subscription.

This recovers latest state, not a history of every transition during downtime.
Runtime reconnect scheduling, post-commit publishing and deletion signalling
remain to be connected to the application lifecycle.

Validation: 22 broker, task-lifecycle and HTTP stream tests pass, as does library
Clippy. Recovery tests cover a cancellation missed while disconnected, multiple
listeners on one task, notifications emitted during reconciliation, missing
records, dropped listeners and failure on a corrupt watched record. An unrelated
corrupt record does not prevent recovery.

`UpdateWorker` now owns a task-update receive thread. Startup requires a confirmed
broker subscription and successful reconciliation. Transport/storage failures
mark it reconnecting; reconnects back off from 100 ms to 5 seconds and reload
active tasks before reporting connected. Malformed notifications are counted
and rejected without unnecessarily dropping a healthy Redis connection.

Every 30 seconds, it also refreshes active tasks to recover latest state after a
writer commits but fails to publish. Shutdown wakes retry waits, stops the loop,
joins its thread and drops the Redis subscription; in-flight repository/policy
operations and reconciliation must finish before the join returns. The worker
exposes connected/reconnecting/stopped state for future runtime readiness wiring.
It is not yet started by the production application, and publishing plus deletion
signalling remain unfinished.

Validation: 13 broker, HTTP stream and receive-worker integration tests pass,
plus library Clippy. Tests stop/restart the isolated Redis process, recover an
unpublished cancellation, reject malformed notifications, verify startup
failure and idempotent shutdown, and exercise the actual 30-second periodic
reconciliation interval without a broker publication.

`PublishingRepository` now wraps committed task inserts and changes with the
existing `task.updated` broker publication. A failed or absent storage mutation
publishes nothing. Notification failure after a confirmed commit leaves the
mutation successful, avoiding a false failure response that could cause a caller
to repeat work. A separately owned monitor exposes publication attempt/failure
counts and the latest redacted broker error, including after the repository is
moved into a task service. No automatic mutation or notification retry occurs.

Publication is synchronous and bounded by the broker client's I/O timeout. It is
not an atomic storage/outbox transaction: the update worker's periodic snapshots
repair latest state after missed publication, without replaying every transition.
Deletion notifications and production repository/startup composition remain open.

Validation: 20 broker, Redis lifecycle and publication integration tests pass,
plus library Clippy. A publishing repository and managed receiver deliver a
committed cancellation between separate task services without manual test
publication. With the notification Redis stopped while storage remains healthy,
commits still succeed, failure counters advance, rejected mutations do not
publish, and later successful publication clears only the current error while
retaining historical failure counts.

Task services now support invalidation listeners alongside status listeners in
the same bounded registry. Current A2A streams use invalidations and reload
storage. Confirmed deletion, a broker-triggered missing-task read, or reconnect
reconciliation can therefore close a stream without fabricating a canceled or
failed task. Status listeners remain limited to real stored statuses.

The publishing repository emits a `task.updated` invalidation after confirmed
deletion, containing the task ID and an informational `deleted` marker. The
receiver ignores that marker for authority and checks storage, just as it
ignores claimed status. Repeated deletion of an absent task publishes nothing.
Publication failures retain the confirmed deletion result and remain visible
through the publication monitor. Runtime composition is still outstanding.

Validation: 25 broker, Redis lifecycle, HTTP stream and publication tests pass,
plus library Clippy. Tests verify local deletion closes an HTTP stream, remote
deletion reaches invalidation listeners without a false status event, and
reconciliation invalidates a missing task after notifications were missed.

`TaskRuntime` now owns the Redis task store, post-commit publisher and managed
update receiver as one lifecycle component. Every part uses the same explicitly
configured Redis endpoint, credentials and database. Startup checks storage and
requires receiver subscription/reconciliation to succeed. Health exposes the
receiver state and publication/rejection counters without claiming whole-app
readiness. Shutdown joins the receiver; callers must stop new task requests
before shutting down the component.

The component does not install API routes, authenticate callers or execute
submitted work. Those production application dependencies remain open.

Validation checkpoint: the complete default Cargo test run passes with 250
tests passed, zero failures and two explicitly ignored PostgreSQL/Docker tests
across 61 test targets (including empty/doc targets). Library Clippy passes.
The runtime integration test uses authenticated Redis on a nondefault database,
exchanges create/cancel/delete notifications between two composed runtimes,
checks publication health and confirms receiver ownership is released on
shutdown. Unavailable storage prevents runtime startup.

Current Agent Card parsing now follows the
[A2A 1.0 schema](https://raw.githubusercontent.com/a2aproject/A2A/v1.0.0/specification/a2a.proto):
ordered `supportedInterfaces` contain endpoint, binding, protocol version and
optional tenant; capabilities include `extendedAgentCard`; security schemes and
OAuth flows use their current one-of representations; requirements use named
scheme/scope lists. Card and skill security references must resolve to defined
schemes. The parser preserves provider, skills, extensions, signatures and
optional metadata, normalizes field aliases, and rejects duplicate aliases,
unknown fields and ambiguous variants.

This is structural metadata parsing, not signature verification, URL trust or
proof that an advertised feature is available. Existing stored-card codecs and
registry methods remain pending their own cutover; no live discovery endpoint
has been enabled by this change.

Validation: 29 current-protocol unit tests and library Clippy pass. Card cases
cover ordered interfaces, field aliases, OIDC/mTLS/API-key/HTTP/OAuth metadata,
PKCE and device flow fields, signature encoding, undefined skill requirements,
retired fields and conflicting security/flow variants.

Typed registry registration, direct lookup and discovery now consume the current
Agent Card. Discovery returns the complete card alongside routing/liveness
metadata, retaining all ordered interfaces and security requirements rather
than flattening them into one URL. Explicit stored roles take precedence over
names, fixing the old plain-name role-selection behavior. A card whose name
does not match its registry key is not advertised.

Older and malformed stored cards remain intact but are excluded from current
discovery. The superseded Rust card normalizer and legacy wire acceptance test
have been removed; historical JSON fixtures remain as evidence. Raw registry
storage, heartbeat and stale-record cleanup continue to operate independently
of the advertised card format. Public route authorization and UI adaptation
remain part of the pending production cutover.

Registry cutover validation: 29 current-protocol unit tests and 11 registry
integration tests pass, including exclusion without rewriting of legacy and
misnamed cards. Library Clippy passes with warnings denied.

The Rust MCP foundation now targets revision `2026-07-28` directly. Its request
parser requires protocol version and client capabilities in each request's
`params._meta`; no initialization handshake or prior connection state supplies
missing metadata. Unsupported versions return `-32022` with supported/requested
versions. Legacy `initialize` receives an explicit upgrade diagnostic.
`server/discover` returns `resultType: complete`, supported versions, explicitly
configured capabilities and server identity metadata. No tools or extensions
are advertised by default. Client identity metadata is self-reported and never
an authorization credential.

Sources: [MCP versioning](https://modelcontextprotocol.io/specification/2026-07-28/basic/versioning),
[base messages and metadata](https://modelcontextprotocol.io/specification/2026-07-28/basic/index),
and [server discovery](https://modelcontextprotocol.io/specification/2026-07-28/server/discover).
This is a transport-independent request/discovery implementation, not a complete
MCP server. HTTP header validation, notification handling, authorization, tool
schemas/execution, subscriptions and multi-round-trip requests remain to wire
or implement. The Python MCP runtime remains until those replacements work.
Validation: six Rust MCP unit tests pass, covering discovery, independent
request metadata, version diagnostics, malformed envelopes, exact integer IDs
and rejected discovery parameters. Library Clippy passes with warnings denied.

The MCP HTTP request validator now applies an explicit Origin allowlist before
body processing, accepts POST JSON requests, and requires one matching version
and method header. Tool calls, prompt reads and resource reads additionally
require a matching name/URI header. Name comparison decodes the standard UTF-8
Base64 sentinel once, validates padding/unused bits, and rejects malformed or
duplicate headers with HTTP 400 / `HeaderMismatch` (-32020). GET/DELETE return
405; old session and replay headers do not establish protocol state.

This implements request validation from the
[Streamable HTTP binding](https://modelcontextprotocol.io/specification/2026-07-28/basic/transports/streamable-http).
It does not mount an authenticated endpoint: notification dispatch, response
content negotiation, schema-driven custom parameter headers and streaming
execution remain pending. Callers must authorize the validated request before
running tools. Ten MCP unit tests pass, covering origins, mirrored header
checks, Unicode/padded/sentinel names, malformed encoding and core metadata.
Library Clippy passes with warnings denied.

The MCP dispatch boundary now composes HTTP validation, request-bound identity
verification, tenant context, and the existing OPA access policy before serving
discovery or invoking tool handlers. Discovery and tool listing require
`mcp:read`; tool invocation requires `mcp:write`. The verified identity supplies
the handler's user/tenant context; clientInfo metadata cannot override it.
Policy/identity unavailability fails closed. Unknown methods use HTTP 404 with
JSON-RPC -32601, and legacy untagged handler results are rejected.

This is the endpoint composition API, not a mounted production route. The
production credential verifier is still required. Tool handlers must perform
their own operation/resource permission checks in addition to MCP access;
this boundary does not grant arbitrary execution. Tool implementations,
streaming, response negotiation, and complete result schema validation remain
pending.
Validation: the two real-OPA integration tests pass, including new MCP cases
for viewer read/write distinctions, API-key scope restrictions, verified
context propagation, unknown methods, invalid identities and transport-first
rejection. Library Clippy passes with warnings denied.

Rust MCP `get_task` and `cancel_task` now target the agent-execution repository
contract, matching Python's AgentBridge storage domain. They must not use the
Redis A2A conversation-task store. A production execution repository adapter
is still required; there is no fallback or in-memory production implementation.
Each call checks `tasks:read` or `tasks:write` against the requested resource
before accessing task storage; callers must bind this access checker to the
same verified identity used by the MCP endpoint. Permission failures remain
HTTP authorization failures. Missing tasks and disallowed cancellation
produce tool error results instead of false success. Successful responses
preserve the complete execution record in structured content and its
matching JSON text representation.

The deterministic tools/list catalog advertises the implemented task tools
with constrained input schemas. Argument validation rejects extra
fields and malformed IDs before resource access. These use the current
[MCP tool result format](https://modelcontextprotocol.io/specification/2026-07-28/server/tools).
The broader Python tool catalog remains until its handlers are replaced, and
the Rust tools are not yet mounted in the production runtime.
Cancellation must atomically verify pending/assigned state, commit the execution
record, and only then publish an update. Running, queued and terminal executions
are not cancellable under the existing bridge contract. Repository results must
match the requested ID; a successful cancellation must report cancelled state.
All execution tools still require the production execution-store adapter.
Validation: four execution-model tests and four MCP execution-contract tests
pass, including all seven execution statuses, preserved workspace/prompt/
priority fields, authorization before repository access, and mismatched result
IDs. These use an explicit repository test double and do not establish durable
PostgreSQL integration. Library Clippy passes with warnings denied.

MCP `list_tasks` now reads execution-repository candidates and authorizes each
record with `tasks:read`. Forbidden records are excluded; identity or policy
unavailability aborts the listing rather than returning a partial success.
Filters retain the Python catalog's `status` and `codebase_id` parameters,
including mapping `working` to the bridge's `running` state. Invalid filters
fail before any repository query. Results use descending priority, ascending
creation time and a deterministic ID tie-breaker. The 1000-record response limit
is applied after authorization/filtering; `truncated` explicitly indicates
additional authorized matches. Count and truncation do not include forbidden
records. The production adapter should push tenant/filter predicates into its
query for scale; this current composition scans its returned candidates.
Validation: all six MCP execution-tool contract tests pass, including listing
filters/order, forbidden records, authorization failures, invalid filters before
storage, and the 1001-record truncation boundary. Library Clippy passes with
warnings denied. This remains contract validation, not PostgreSQL integration.

`Endpoint::handle_execution` now composes the authenticated MCP dispatcher,
execution tools and OPA resource checks. It creates a private request-scoped
identity snapshot from the already verified user context, so resource checks
cannot silently switch credentials or use clientInfo as identity. The credential
verifier is called once per request; each resource decision uses OPA with that
same identity. This entry point accepts one execution repository that also
implements resource resolution, so both checks use the same store.
It does not supply the pending production credential or database adapters.
Validation: the real-OPA integration suite passes with the composed MCP path.
Cases cover independent MCP/resource scopes, foreign-tenant read/cancel denial,
no repository calls after denied single-task access, authorized cancellation,
and exclusion of foreign records from listings. Each case asserts a single
credential-verification call. Execution storage is a contract test double;
this does not prove PostgreSQL persistence. Library Clippy passes.

Execution cancellation now has a parameterized PostgreSQL statement exported
as `execution::repository::CANCEL_SQL`. It locks the tenant-matched execution
before deciding whether pending/assigned state permits cancellation, updates
status/completion/update time, and returns the changed record. Worker ownership,
prompt and metadata are retained. Missing and foreign-tenant IDs share the same
missing outcome. Non-cancellable states return no task payload. Empty tenant
IDs cannot select a row. Global/null-tenant executions need an explicit future
storage authorization path; this statement does not bypass tenant checks.

Adapters must execute this in a transaction, wait for commit confirmation and
only then report success or publish a notification. A returned row before
COMMIT is provisional. The statement alone does not implement the production
PostgreSQL transport or the complete execution repository.
Validation: the explicit PostgreSQL integration test passed in a disposable,
network-isolated postgres:16-alpine container. It covers every execution state,
repeat cancellation, foreign/missing/empty-tenant rejection, retained task
fields, transaction rollback, and a concurrent worker claim holding the row
lock before cancellation. Cancellation observes the committed running state
and leaves the worker claim intact. No application database was used.

`execution::cancel::Write` now prepares bound cancellation parameters with an
explicit UTC timestamp and consumes the write once through a commit-confirming
database interface. It distinguishes unknown commit outcome, unavailable storage
and invalid results. Before publication it checks the returned execution ID,
tenant, cancelled state, creation timestamp, and cancellation/update timestamps.
Missing/non-cancellable outcomes require a null task payload and do not publish.
Publication errors accompany the committed task rather than trigger a write retry.
A malformed result after commit also must not be treated as proof of rollback.

Validation: four cancellation-adapter tests and one explicit PostgreSQL adapter
test pass. The PostgreSQL test observes the committed state through a separate
connection inside the publication callback and preserves that state when the
callback reports a broker outage. Unknown outcomes, malformed rows and bound
parameters are covered by contract tests. Clippy passes with warnings denied.
The PostgreSQL transport in the integration test is test-only; production
transport and repository wiring remain pending.

Execution reads now have parameterized PostgreSQL queries and a tenant-scoped
Rust `execution::read::Reader`. Single reads bind tenant and execution ID;
list reads bind tenant and preserve descending priority / ascending creation
time / ID ordering. Both SQL predicates require a nonempty tenant, excluding
foreign and null-tenant rows. The decoder independently rejects foreign tenant
IDs, mismatched single-read IDs, duplicate list IDs, missing required fields and
invalid creation timestamps. Query failures remain failures rather than empty
successful listings. Returned records preserve execution-specific fields.

The reader still needs the production query transport. Per-resource OPA checks
remain required above it, and global/null-tenant records need a separate explicit
authorization path. It does not reinterpret A2A conversation tasks as executions.
Validation: three reader contract tests and one explicit PostgreSQL integration
test pass. PostgreSQL confirms tenant isolation, global-row exclusion, stable
priority ordering, missing-ID behavior and bound handling of SQL-like IDs.
Clippy passes with warnings denied. Integration used a disposable network-isolated
database, not application data.

`execution::store::Store` now implements the execution Repository contract by
composing tenant-scoped reads and commit-confirmed cancellation. It takes an
explicit database transport and publisher, retains the verified tenant scope,
and exposes publication attempt/failure counters. Unknown commit outcomes stay
`OutcomeUnknown` through the repository API. No retries or publications occur
on unconfirmed writes. Publication failure preserves the committed cancellation
as success while recording the failed notification attempt. The database borrow
ends before invoking the publisher. This request-scoped composition does not
supply a production transport, global-task access, or replace OPA checks.
Validation: the full default Rust suite passes with 279 tests, zero failures and
five opt-in PostgreSQL tests skipped. The expanded PostgreSQL repository test
was run explicitly and passed: it exercises reads, tenant isolation, cancellation,
commit visibility, broker failure counters and repeat-cancellation behavior
through Store. Two store contract tests cover unknown outcomes and no retry/
publication on failures. Library Clippy passes with warnings denied.

The concrete execution Store now resolves policy resources through its own
validated tenant-scoped reader. A missing, foreign or null-tenant row is denied;
query failures and malformed rows remain unavailable errors. Scope comes from
the actual row validated against the fixed repository tenant, not task metadata.
The execution table has no authoritative per-user owner column, so owner_id is
explicitly absent; metadata cannot impersonate an owner. This preserves tenant
and permission policy without inventing per-user ownership evidence.
Validation: three store tests, both real-OPA integration tests, and the expanded
PostgreSQL repository test pass. They cover metadata impersonation rejection,
missing/foreign/global scope denial, failure propagation and the composed MCP
interface using one data/resource repository. Library Clippy passes. Production
credential verification and database transport are still required.

A native PostgreSQL transport now uses Rust standard-library Unix sockets
without third-party crates, subprocesses or system-library bindings. This
resolves the local peer/trust transport path without making assumptions about
the still-unresolved TLS/password/identity boundary. It requests current wire
protocol 3.2 and accepts explicit server negotiation down to older supported
minor versions. Startup requires authentication success and UTF-8 encoding;
password/SASL challenges are rejected rather than silently bypassed.

Single-statement queries use Parse/Bind/Describe/Execute/Sync with separate
text or NULL parameters. Results retain text columns, rows, command completion
and transaction state. Frames, total response bytes, column/row counts and
operation deadlines are bounded. Server/protocol/I/O errors close the session;
there is no automatic retry or reconnect of potentially committed operations.
Only SQLSTATE is exposed for server errors, not server-provided query details.

Sources: PostgreSQL's [current message formats](https://www.postgresql.org/docs/current/protocol-message-formats.html)
and [message flow](https://www.postgresql.org/docs/current/protocol-flow.html).
TCP/TLS, password authentication, COPY, asynchronous notifications, query
cancellation, multi-statement migration batches, and production repository
wiring remain outside this first local transport implementation.
Validation: three protocol tests pass (3.2 backend-key framing, rejection of
password authentication without sending credentials, and oversized-frame/config
rejection). The opt-in real PostgreSQL test passed using only native Rust socket
I/O for all database operations: 3.0 negotiation with PostgreSQL 16, separate
Unicode/quoted/empty/NULL parameters, transaction state, cross-connection commit
visibility, and rollback after a server error closes the session. Docker is
used only to start the isolated test database. Library Clippy passes. The 3.2
negotiation response is decoded using the packed protocol version emitted by
[PostgreSQL's implementation](https://github.com/postgres/postgres/blob/REL_16_STABLE/src/backend/postmaster/postmaster.c).

`postgres::execution::Database` now implements the execution read and cancellation
transport interfaces using the native Unix-socket Session. It accepts only the
repository's known SQL statements, sends values as protocol bind parameters,
checks result shape and transaction state, and owns BEGIN/COMMIT boundaries.
Read and cancellation failures discard the connection. Any failure during
COMMIT remains OutcomeUnknown; there is no implicit reconnect or write retry.
The validated Store can now perform its real reads and cancellations without
Python, psql, libpq, or third-party Rust dependencies at runtime.

Validation: the native execution repository integration test passed against
an isolated PostgreSQL server. All setup and repository database operations used
the Rust transport. It covered tenant isolation, resource scope, committed
cancellation visibility before publication, failed-publication counters,
repeat cancellation, and a deferred constraint-trigger failure at COMMIT that
produced OutcomeUnknown without publication. Subsequent use of the failed
connection returned unavailable instead of reconnecting. Library Clippy passes.
This completes the local peer/trust execution transport path; authenticated API
runtime wiring, migration batches, TLS and password authentication remain pending.

The native PostgreSQL transport now also supports bounded simple-query batches
for trusted migration scripts, leaving PostgreSQL to parse statements and
quoted function bodies. Request values still use the extended-query bind path.
`postgres::migrations::Database` implements the startup migration session with a
dedicated connection, the existing advisory lock, transactional base-schema
initialization, bound tracking names, and atomic script/tracking commits. Errors
close the connection, releasing the lock and rolling back an open transaction;
commit failures remain explicitly uncertain and are never retried automatically.

Validation: a real isolated PostgreSQL database applied the complete discovered
migration plan through the native Rust transport, then skipped it on a second
run. A failing multi-statement migration rolled back both DDL and its tracking
entry. Tests also verified lock release, dollar-quoted bodies, SELECT results
within batches, and a quoted migration name stored through a bind parameter.
The three default wire tests and library Clippy passed. This supplies the local
migration adapter; startup wiring and production authenticated transports still
remain. The Python startup path is not removed until its replacement is wired.

The Rust executable now invokes the native migration adapter before binding its
HTTP listener. Normal startup requires explicit socket, role, database, and
migration-directory arguments. It discovers the plan before connecting and
exits unsuccessfully on discovery, connection, or migration failure. The
`--migrate-only` mode applies the same setup and exits; explicit `--probe-only`
is reserved for HTTP transport diagnostics and rejects database options.
No database URL, credentials, or server-provided error text are logged.

Validation: the executable integration test passed against isolated PostgreSQL.
It observed the migration-complete message before the listener announcement,
verified committed data through an independent connection, checked repeat-run
skipping via `--migrate-only`, and confirmed that a failing migration rolls back
its write and prevents the listener from opening. Both binary CLI/probe tests
and binary Clippy passed. Readiness remains 503 pending authenticated dispatch
and the remaining persistent services; this is not the API cutover yet.

`postgres::conversations::Database` now resolves authoritative workspace and
session ownership and reads session lists, details, and message history through
the native PostgreSQL connection. All identifiers and limits are separately
bound parameters. Reads require the existing authorized workspace/session
bindings and validate database envelopes using the established conversation
codecs. The SQL rechecks current tenant ownership for every read, including
legacy sessions whose tenant is inherited from their workspace. Connection
errors discard the session; the adapter never reconnects implicitly.

Validation: an isolated PostgreSQL plus real repository OPA policy test passed.
It checked workspace ownership, missing/foreign/conflicting session exclusion,
SQL-like identifiers, history ordering and limits, empty legacy history, lists
and details, and denial through previously valid bindings after workspace tenant
ownership changed. Library Clippy passed. The test uses a synthetic verified
identity to isolate database/policy behavior; it does not prove cryptographic
login verification. Conversation writes, resume dispatch and authenticated HTTP
composition still need native runtime wiring.

The native conversation adapter now implements both message and session write
contracts, including their worker-specific SQL variants. It accepts only the
known parameterized statements, validates scalar bind values, owns explicit
BEGIN/COMMIT boundaries, and returns IDs only after a confirmed commit. Returned
IDs are checked against the requested record before commit. Connection or result
failures close the connection; COMMIT failures return OutcomeUnknown and never
trigger automatic write retries. Existing write plans still control publication
after confirmation and distinguish denied writes from successful writes.

Validation: the real PostgreSQL/OPA conversation test passed with session creation,
quoted Unicode message content, numeric and NULL fields, independent-connection
visibility before publication, cache publication failure, cross-session ID
collision denial, a deferred constraint failure at COMMIT, and no reuse of the
failed connection. Both worker SQL variants accepted an assigned worker and
returned no rows after reassignment; stale tenant bindings could not write after
workspace ownership changed. Library Clippy passed. This completes the native
conversation read/write adapter, not authenticated endpoint or resume wiring.

The native conversation database now also implements resume-task creation and
active-session persistence. Both use the same explicit transaction boundaries
and commit confirmation as conversation writes. Task creation retains its
creation-only ID semantics and current session/workspace/worker tenant checks;
activation validates the returned workspace ID instead of the input session ID.

Validation: the PostgreSQL/OPA conversation integration test now runs the actual
remote-resume orchestration with native persistence. Its publication callback
observed both the saved prompt and pending task through an independent connection,
including the correct tenant and resume-session metadata. Notification failure
preserved the committed result. Duplicate task creation and a worker whose tenant
changed were denied without publication; active-session persistence succeeded
before ownership changed and was denied afterward. Library Clippy passed. This
connects resume persistence to real storage, but does not yet expose authenticated
HTTP resume routes or prove execution by a live remote worker.

Native conversation storage now supplies the resume-target and worker-assignment
resolver contracts. Resume routing loads the current workspace/session join and
worker tenant, then uses the existing decoder to distinguish a remote worker,
a local agent port, or starting an agent. The decoder rejects a changed workspace
path or conflicting worker tenant. Worker synchronization assignment lookup joins
the current workspace and registered worker under the requested tenant; it does
not trust a worker's claimed workspace list or connection cache.

Validation: the PostgreSQL/OPA conversation test passed for remote routing,
local-port routing, zero/NULL port start behavior, missing and foreign assignment
lookups, SQL-like identifiers, changed workspace paths, and workers moved to a
different tenant. Existing conversation writes and remote-resume persistence
checks remained in the same passing integration run. Library Clippy passed.
Authenticated HTTP dispatch and live worker lifecycle wiring remain outstanding.

`postgres::conversation_http::read` composes the durable session-list, session-
detail and message-history HTTP handlers with request-scoped identity verification,
OPA permission checks, and authoritative PostgreSQL workspace/session resolution.
The same database supplies ownership and content. Unrelated routes are left to
the caller, and all handled responses prohibit caching. This is the durable read
path; optional cache/local-agent sources remain in the existing source-selection
handlers for later runtime composition. The binary does not expose these routes
until a cryptographic request identity provider is wired.

Validation: parsed HTTP requests passed through this composition in the real
PostgreSQL/OPA integration test. It covered successful lists/details/history,
workspace/codebase route aliases, history limits, rejected identity (401), foreign
workspace (403), foreign/missing session (404), unsupported method (405), invalid
limit (422), and no-store responses. A subsequent HTTP request was denied after
workspace ownership changed. Existing native conversation write and resume checks
also passed in that run. Library Clippy passed.

Native conversation storage now provides the profile and ownership lookups used
by worker notification. Profile lookup binds the requested slug and verified
tenant, admitting tenant-owned profiles or explicitly shared builtins with no
tenant owner. A foreign tenant's builtin flag does not make its profile shared.
User-only profiles cannot be authorized by this tenant-only lookup. Profile
restriction columns pass through the existing strict decoder, retaining SQL
NULL versus empty-array semantics. Worker ownership is re-read through the
workspace/registered-worker tenant join rather than inferred from task metadata.

Validation: the PostgreSQL/OPA conversation test now initializes its database
through the complete migration plan. It verified owned/shared profile access,
foreign/unshared profile exclusion, quoted identifiers, invalid restriction
rejection, empty tools versus NULL namespaces, and current versus former/foreign
worker ownership. Existing HTTP reads, conversation writes and resume checks
also passed in that integration run. Library Clippy passed. Live authenticated
worker registration and final notification/runtime composition remain pending.

`postgres::conversation_http::RemoteResume` now composes request identity/OPA
checks, authoritative session and target resolution, native prompt/task commits,
and profile/ownership-backed worker notification. It uses separate read/write
connections to the same database for post-commit lookups. Non-remote targets
explicitly report unavailable until local lifecycle composition exists; they are
never silently queued as remote work. The binary still requires a cryptographic
identity provider before exposing this composition.

The SSE integration test exposed an ownership bypass in resume notification:
matching a persistent personality could skip ownership lookup and notify a
former worker. Resume notification now uses `ConnectedRegistry::notify_owned`,
which requires current workspace ownership even for an advertised workspace or
matching persistent personality. Other generic notification behavior is unchanged.

Validation: the PostgreSQL/OPA integration test exercised the remote-resume HTTP
composition and consumed actual HTTP SSE streams. The current worker received
the committed task and profile scoping; former and foreign-tenant workers received
no task. Unsupported methods, local targets and foreign workspaces were rejected.
Both OPA integration tests and library Clippy passed. This proves task queueing
and notification delivery, not execution by a live external agent.

The native resume HTTP composition is now named `ResumeEndpoint` and dispatches
to either remote resume or an existing local agent based on the authoritative
resume target. Local transport uses only 127.0.0.1 and the stored agent port;
request content cannot supply an agent URL. The existing local sequence commits
the prompt, initializes/sends to the recorded session, then commits the active
session after agent success. A target requiring agent startup still returns an
explicit unavailable response until lifecycle management is implemented.

Validation: the PostgreSQL/OPA integration test now includes a loopback HTTP
agent fixture. It checked the exact encoded session/directory URLs, prompt
visibility from an independent PostgreSQL connection before both agent requests,
absence of the active-session update during those requests, and the final active
session after a successful response. The same run retained remote/SSE and access
control checks. Library Clippy passed. This fixture verifies protocol composition;
it is not an end-to-end run of an external agent executable.

Inspection of the separate agent repository's current crates layout confirmed
`serve --port --hostname` and mandatory bearer authentication outside `/health`.
The native loopback client now supports an explicit bounded bearer credential;
`LocalAgent::with_bearer` and `ResumeEndpoint::local_bearer` connect it to resume.
The endpoint refuses local resume without that credential before saving a prompt
or contacting the agent. Invalid/empty/oversized/header-injecting credentials are
rejected before I/O. No ambient environment or inbound user header supplies this
service credential, and no Debug/log output exposes it. Provisioning the credential
and launching an absent agent remain runtime integration work.

Validation: the full pre-credential checkpoint passed 283 tests across 65 targets
with 10 opt-in tests skipped. All-target Clippy then identified one collapsible
conditional in an existing MCP test; that was fixed, and all-target Clippy passed.
After the credential change, the full library suite and focused PostgreSQL/OPA
conversation integration passed. The latter verifies a missing credential stops
resume and both actual loopback init/message requests carry the configured bearer
header. Existing commit ordering, tenant and worker-notification checks passed.

`conversations::agent_process` adds a native owner for a local agent child process.
It requires a writable authorized workspace binding and explicit executable,
port, environment, credential and startup timeout. The command uses the verified
current CLI (`serve --hostname 127.0.0.1 --port ...`) without shell expansion;
it clears inherited environment, then supplies the configured environment,
CODETETHER_AUTH_TOKEN and NO_COLOR. It rejects a busy port before launch, checks
child exit while waiting for HTTP health, and kills/reaps the direct child on
failed startup or owner drop. It never adopts another process or retries a launch.

Validation: the PostgreSQL/OPA integration test compiled and launched a disposable
std-only Rust fixture, verifying exact CLI arguments, working directory, explicit
credential/environment, read-only binding rejection, occupied port, successful
health readiness and stop, early exit, timeout and invalid-credential rejection.
All-target Clippy passed. This is a process primitive, not a complete lifecycle
manager: the caller must serialize starts across API instances and publish the
resulting state to PostgreSQL. The port preflight is not atomic socket transfer,
and /health establishes readiness rather than cryptographic process identity.
Only the direct child is owned; descendant supervision remains separate work.

`postgres::agent_start` now reserves local startup using a dedicated PostgreSQL
transaction. It locks the tenant-owned workspace row with NOWAIT, verifies the
recorded path and absence of a remote worker/running local port, and obtains a
nonblocking advisory transaction lock for the requested port. It also rejects a
port already recorded against another workspace. Dropping the reservation closes
the connection and rolls back; publication updates port/status under the same
lock and only succeeds after confirmed COMMIT. Commit uncertainty is explicit.

Validation: independent connections in the PostgreSQL/OPA integration test
verified read-only binding rejection, same-workspace and same-port contention,
rollback/release on abandonment, committed port/status visibility, rejection of
an already-running workspace, and rejection of an already-published port. The
existing process lifecycle, conversation and resume tests also passed. All-target
Clippy passed. This coordinates participating API starters; integration with the
owned process, shutdown state cleanup and crash reconciliation remain pending.

Startup reservations now expose `launch`, connecting the native process owner to
the database transaction. It checks that workspace, tenant, path and configured
port match the reservation, keeps the row/port locks through readiness, verifies
the child has not exited, and publishes running state before returning the owned
child. Any startup or publication failure drops the owner and stops the child;
COMMIT uncertainty remains an explicit persistence error without automatic retry.

Validation: the PostgreSQL/OPA integration test launched the disposable Rust
agent through a reservation and observed its committed port/running status from
another connection. Early process exit rolled back without publishing a port.
A deferred trigger raised during COMMIT; the call reported OutcomeUnknown, the
child released its listening port, and the database retained no agent port.
All-target Clippy passed. Keeping the returned owner alive, clearing state on
normal shutdown, and reconciling uncertain/crashed startup are still lifecycle
manager responsibilities to wire before enabling automatic HTTP startup.

Migration 039 adds a nullable UUID agent_generation to workspace records. Native
startup publishes a fresh generation with the running port. Reserved launch now
returns a Managed owner, which stops/reaps the direct child and transactionally
clears port/generation/status only when workspace, tenant, path, port, generation,
and local ownership still match. A stale owner returns without overwriting a
newer record. Cleanup errors, including uncertain commits, are reported and are
not automatically retried by Drop. Dropping a live owner attempts this same cleanup;
callers needing error reporting must stop explicitly.

Validation: the native PostgreSQL/OPA integration applied migration 039, launched
the fixture, verified explicit stop clears its generation and port, verified
idempotent repeated stop, and verified owner drop cleanup. Replacing the stored
generation before stopping the old owner left the newer running record intact.
Existing launch failure/commit failure and conversation tests also passed.
All-target Clippy passed. Host/API crash recovery and automatic startup route
integration remain outstanding; no PID-only process adoption was introduced.

`postgres::agent_registry::Registry` retains managed child owners across requests.
It serializes local start/stop operations, delegates cross-instance exclusion to
PostgreSQL reservations, rejects duplicate live starts, and supports explicit
stop plus polling for exited children. Cleanup retains generation checks and
returns process/database failures. Dropping the registry stops its remaining
owned children. No database PID is adopted or used as a kill target.

Validation: the PostgreSQL/OPA integration verified retained startup, duplicate
start rejection, read-only stop rejection, explicit stop and missing-owner
results. A controlled fixture exit was detected and cleaned up by reap_exited;
repeated polling was empty. Dropping a registry with a live fixture cleared the
port/status and released its listener. All-target Clippy passed. Background
polling, HTTP on-demand startup composition and recovery after the API itself
crashes still remain to be wired.

`postgres::agent_monitor::Monitor` periodically reaps exited processes through
the owned-agent registry, with counters for polls, reaped children and cleanup
failures. Its thread holds only a weak registry reference between polls and has
an interruptible interval wait. Explicit shutdown joins the thread; Drop uses
the same shutdown path. An in-flight cleanup remains bounded by its configured
database timeout rather than being retried or abandoned mid-transaction.

Validation: the unit test rejects invalid intervals and interrupts a 60-second
wait promptly, with idempotent shutdown and no retained strong registry owner.
The real PostgreSQL/OPA/process integration test triggered a child exit and let
the monitor, without manual reaping, clear the recorded agent port. Cleanup
reported one reaped child and zero failures. All-target Clippy passed. The
monitor is ready for runtime composition; automatic HTTP startup and API-crash
reconciliation remain outstanding.

`postgres::agent_runtime::Runtime` now composes explicit executable/environment,
service credential, bounded port range, native database reservations, retained
process owners and background cleanup. Only pre-launch port contention permits
trying another configured port; failed launches or uncertain writes are not
retried. `ResumeEndpoint` can use this runtime for Start targets, then execute the
existing local resume sequence. Existing local targets use the same runtime
credential. Missing runtime configuration remains an explicit unavailable result;
uncertain startup publication has a distinct HTTP error code.

Validation: the PostgreSQL/OPA integration issued HTTP resume against a workspace
without an agent, launched the disposable Rust process, persisted its port and
session, and completed the request. A second request preserved the same launch
generation, proving reuse rather than restart. Runtime stop cleared the port.
The broader conversation/lifecycle integration and all-target Clippy passed.
This is test-verified runtime composition; the binary still needs cryptographic
identity wiring and deployment configuration before exposing application routes.

`postgres::usage::Connection` now implements the usage SQL transaction adapter
with the native PostgreSQL transport. Only the established lock, lookup and
charge statements are accepted; values remain bound parameters. Typed database
rows are decoded through JSON, transactions require the expected server state,
and failed sessions are discarded without reconnecting. The existing usage
orchestrator retains READ COMMITTED locking, duplicate/conflict checks and
explicit uncertain-commit handling.

Validation: a separate isolated PostgreSQL integration test applied the full
migration plan, then verified an initial prepaid charge, exact replay reuse,
conflicting-count rejection and foreign-session rejection. Two concurrent
connections submitted the same new usage key and produced one charge with a
shared receipt ID. A deferred trigger failed at COMMIT; neither its usage row
nor its balance deduction remained. All-target Clippy passed. Worker HTTP usage
composition and the remaining billing service endpoints still require wiring.

### Native worker synchronization composition

`postgres::conversation_http::SyncEndpoint` connects session and message sync
routes to native PostgreSQL writes. Each request requires a verified policy
identity and worker identity, OPA workspace authorization, and the current
registered worker assignment. Payload worker IDs must match that verified
worker. Message sync additionally binds the existing session to its workspace.
SQL writes recheck ownership; HTTP responses are not cacheable.

Usage recording opens a dedicated native PostgreSQL connection for each
idempotent charge. A usage failure is reported through the existing usage-error
header after successful message persistence, without replaying messages. This
composition does not yet expose these routes from the executable; production
credential verification and complete API cutover remain outstanding.

Validation covers real PostgreSQL and OPA session/message synchronization,
forged worker IDs, changed assignments, and persistence during a usage database
outage. Existing usage transaction tests cover replay, concurrent duplicate
charges and uncertain commits.

### Bundled startup migrations

The Rust build now packages all numbered migrations into the executable using
only the standard library. Startup defaults to that embedded plan;
`--migrations DIR` remains an explicit replacement for development and migration
failure testing. The build watches the migration directory for additions,
changes and removals, excludes administrative RLS scripts, and rejects invalid
migration files. Embedded and externally loaded SQL use the same transaction
wrapper normalization.

This removes the runtime dependency on the Python source directory. SQL still
lives in the shared `a2a_server/migrations` directory at build time while the
remaining Python consumers are being replaced. The change does not move or
modify existing SQL or remove the remaining Python application.

Validation: eight migration/CLI tests passed, including equality of bundled and
filesystem plans. An isolated PostgreSQL test ran a copied executable with an
empty environment from a directory containing only that executable: its first
run applied the bundle, and its second skipped all migrations while preserving
tenant data. The external-plan startup/failure test and all-target Clippy passed.

### Native conversation request dispatcher

`postgres::conversation_runtime::Runtime` now dispatches conversation reads,
worker synchronization and session resumes through the existing native endpoint
implementations. One explicit database configuration supplies read/write and
usage connections. A request credential verifier runs once before database
access; its request-scoped identity supplies both policy and worker identity
views. Unrelated routes are passed through without authentication or database
work. Dependency and authentication failures remain non-cacheable failures.

The runtime owns the shared worker registry and optional local process runtime,
so it can be used by the native multithreaded HTTP server. An isolated integration
test exercised that server over real loopback HTTP with PostgreSQL and OPA:
session creation, message synchronization, history retrieval, anonymous denial,
forged-worker denial, cross-tenant denial, and exactly one authentication call
per handled request all passed. Test credentials are synthetic; this is not proof
of production credential verification. All-target Clippy passed. The CLI still
serves probes until the production authentication/deployment boundary is wired.

### Native PostgreSQL MCP execution adapter

`postgres::execution_http` connects the authenticated MCP endpoint to native
PostgreSQL execution storage for `get_task`, `list_tasks` and `cancel_task`.
Protocol/origin checks and MCP authorization precede connection creation. The
verified tenant selects the store; resource authorization uses that same store.
Discovery does not open PostgreSQL. Cancellation notifications run only after
confirmed commit, with failures reported separately through
`X-CodeTether-Publication-Errors` rather than retrying the write. Responses use
`Cache-Control: no-store`.

The PostgreSQL/OPA integration test verifies stored task reads, tenant filtering,
foreign-task denial, cancellation visibility from a separate connection before
notification, notification failure reporting, and no second notification on a
repeat cancellation. It also exercises discovery and rejected origins with an
unavailable database. This is an adapter for the eventual application dispatcher;
production credential verification and CLI route exposure remain unfinished.

### Shared HTTP dispatch for MCP and conversations

The native conversation runtime now optionally serves `/mcp` through the native
execution adapter, sharing its credential provider, OPA instance and PostgreSQL
configuration. MCP enablement requires discovery settings, an explicit origin
allowlist and a cancellation publisher. Protocol/origin validation runs before
credential verification; verified requests use one authentication call. The
runtime still does not supply a production cryptographic identity provider.

The real HTTP/PostgreSQL/OPA integration test now exercises MCP discovery,
execution lookup and durable cancellation alongside conversation sync. It
verifies cross-tenant and anonymous denial, no authentication for a rejected
origin, and one credential verification per accepted request. The test and
all-target Clippy passed. CLI activation remains pending production identity
and deployment configuration.

### Native current-tenant endpoint

The shared runtime now dispatches `GET /v1/tenants/me` to native PostgreSQL.
The endpoint preserves the existing authenticated self-lookup behavior: use the
verified tenant ID first, then fall back to the verified realm when that ID has
no row. URL and body fields never select a tenant. The response explicitly
projects the eight existing tenant response fields; no new database columns
are exposed automatically. Missing association returns 404, while database or
invalid stored-record failures return 503. All responses are non-cacheable.

The HTTP/PostgreSQL integration test covers authenticated lookup, anonymous
rejection and method rejection. Direct endpoint checks cover lookup precedence,
realm fallback, ignored caller scope, SQL-like identifier input, missing
association, malformed identity, unavailable database and an invalid stored
plan. The integration test and all-target Clippy passed. The credential provider
remains a required deployment dependency; the test uses synthetic identities.

### Native dashboard workspace listing

The shared runtime now serves `GET /v1/agent/workspaces/list` from PostgreSQL.
It verifies identity and OPA `codebases:read`, then binds the caller's tenant in
SQL before grouping paths. The query projects the existing durable workspace
response fields; it does not merge process-local or Redis snapshots. Duplicate
selection prefers a tenant-matched active worker seen within 300 seconds, then
worker ownership, update/create time and stable ID. Paths are compared as stored,
without expanding them against the API host's home or current directory.
`include_duplicates=true` returns the raw tenant-scoped rows. Listings exceeding
4096 rows fail explicitly instead of silently returning an incomplete list.

Real HTTP/PostgreSQL/OPA validation passed for tenant isolation despite shared
paths, active-worker preference, duplicate metadata, raw listings, invalid query
values and anonymous rejection. All-target Clippy passed. This endpoint is part
of the native dispatcher, not yet enabled by the production CLI.

### Native dashboard worker listing

The shared runtime now serves `GET /v1/agent/workers` after verified identity and
OPA `workers:read` authorization. PostgreSQL rows and connected-worker snapshots
are scoped to the caller's tenant. Model substring search, online-only filtering,
and the default 24-hour offline cutoff are supported; zero disables the offline
cutoff. Connected workers bypass heartbeat-age filtering. Responses retain the
durable worker fields and runtime labels without exposing arbitrary new columns.
Invalid/duplicate filter values are rejected and results are non-cacheable.

The real HTTP/PostgreSQL/OPA integration test passed for tenant isolation, offline
cutoff/override, case-insensitive encoded model search, connected stale-heartbeat
workers, malformed filters and anonymous requests. All-target Clippy passed.
As with the other migrated routes, production CLI exposure awaits credential
verification and deployment configuration.

### Native individual worker lookup

The worker adapter and shared runtime now support `GET /v1/agent/workers/{id}`.
OPA receives the worker resource ID, and SQL binds both that ID and the verified
tenant. Direct lookup bypasses collection age/search filters so offline workers
remain inspectable. Missing and foreign workers both return 404; storage failures
remain 503. Single-segment percent decoding rejects encoded slashes and traversal
segments. HTTP/PostgreSQL/OPA tests passed for stale-worker retrieval, encoded
identifiers, ignored caller tenant fields, foreign/missing workers, malformed
paths, unsupported methods and anonymous access. All-target Clippy passed.

### Native validation checkpoint

`rust-api/check.sh` provides a reproducible regular validation command and a
separate `postgres` mode. Both guard against normal/build/dev third-party Rust
dependencies and use locked, offline Cargo commands. The regular mode runs
all-target Clippy and the regular test suite; PostgreSQL mode serializes the
isolated schema and wire integration suites. Tool prerequisites are checked
explicitly, without automatic installation or application database access.

Checkpoint after individual worker lookup: the full regular suite passed 286
tests across 65 test targets, with 12 PostgreSQL tests excluded by default.
All 12 PostgreSQL tests then passed through the new command (five schema tests,
seven wire/runtime tests). All-target Clippy passed and the dependency tree
contained only the API crate. This verifies the currently implemented subset;
it does not establish complete Python migration or production authentication.

### Native worker heartbeat persistence

The shared runtime now dispatches `POST /v1/agent/workers/{id}/heartbeat` to a
native PostgreSQL transaction. The verified worker ID must match the route;
the UPDATE also binds its verified tenant. Request body IDs are ignored.
The handler returns success only after a confirmed COMMIT, returns 404 for a
missing or differently owned registration, and reports an unconfirmed commit
without retry. It never reconstructs registration from unverified cached data.
Responses are non-cacheable.

HTTP/PostgreSQL integration validation passed for persistence, ignored payload
scope, mismatched worker IDs, anonymous access, method rejection and tenant
reassignment. A deferred database trigger failed at COMMIT: the endpoint returned
`heartbeat_outcome_unknown` and the prior heartbeat remained intact. All-target
Clippy passed. Production credential verification and CLI activation still remain.

### Native atomic worker registration

The shared runtime now dispatches `POST /v1/agent/workers/register` through
verified worker identity to a native PostgreSQL registration transaction.
Worker metadata, advertised workspace IDs and supplied agent definitions commit
together. Worker ID conflicts cannot transfer tenant ownership, and conflicting
agent-definition ownership rolls back the worker update. Re-registration retains
the original registration timestamp. Capabilities are normalized and the existing
harvester capability inference is preserved. Advertised workspace IDs are stored
by migration 040 as routing hints; they do not assign workspace ownership.

The HTTP/PostgreSQL integration test passed for registration, payload identity
and tenant isolation, malformed requests and anonymous/method rejection. Native
transaction checks cover updates, capability normalization, tenant conflicts,
agent conflicts, duplicate definitions, and rollback of worker/agent changes when
a deferred trigger fails at COMMIT. All-target Clippy passed. The new migration
was applied by the isolated database fixture. Production credential verification,
CLI activation and replacement of the remaining Python paths remain pending.

### Native worker unregistration and guarded connection cleanup

The shared runtime now supports `POST /v1/agent/workers/{id}/unregister` for the
verified worker identity. The native transaction locks its tenant-owned row and
cascading dependants, rejects inconsistent foreign-tenant references, and deletes
the worker only after those checks. Same-tenant agent definitions cascade away;
workspace records remain with their worker assignment cleared. Missing or foreign
registrations return 404. Unconfirmed commits return an error without retry.

Live registry cleanup uses an opaque token captured before the database
transaction. The registry retains the last connection generation through a
normal disconnect, so a reconnect cannot be removed by an older cleanup token,
even if that newer connection has already closed. Cleanup runs only after a
confirmed database commit; superseded or failed cleanup is reported separately.

Validation covers ten connected-worker tests, including reconnect and wrong-
registry token rejection. The PostgreSQL integration test covers cross-tenant
references, dependent cleanup, missing/foreign registrations and a deferred
commit failure that preserves both database records and live connection state.
HTTP checks cover method, anonymous and mismatched-worker rejection. All-target
Clippy passed. Production identity and CLI activation remain outstanding.

### Native REST execution reads and cancellation

The shared runtime now serves `GET /v1/agent/tasks/{id}` and
`POST /v1/agent/tasks/{id}/cancel` through the same native execution store as MCP.
OPA permission checks precede database creation and resource-specific checks use
the tenant-scoped store. The runtime now owns one cancellation publisher shared
by REST and MCP. Notifications remain post-commit, with delivery failures reported
separately. State conflicts return 409 and unconfirmed commits return an explicit
503. Missing/foreign resource authorization returns the same 403 without revealing
cross-tenant existence. Responses are non-cacheable.

Real HTTP/PostgreSQL/OPA validation passed for encoded IDs, stored task content,
successful cancellation, repeated/running-state conflicts, tenant isolation,
anonymous access and method checks. A deferred database trigger verified that a
failed commit leaves the task pending and returns `cancellation_outcome_unknown`.
All-target Clippy passed. Worker polling/claims and lease/checkpoint transactions
remain separate unfinished integration work, as do production identity and CLI
activation.

### HTTP version-validation recheck (2026-11-23)

The Rust codecs contain A2A wire version `1.0` and MCP revision `2026-07-28`;
these are implementation targets, not proof of complete protocol conformance.
The published [MCP Streamable HTTP specification](https://modelcontextprotocol.io/specification/2026-07-28/basic/transports/streamable-http)
requires mirrored headers to agree with the request body and defines distinct
errors for header mismatch (`-32020`) and unsupported versions (`-32022`).
The HTTP parser now checks header/body consistency before rejecting a version
it does not support. Matching future versions return the supported-version
list; missing, duplicated or conflicting version headers return header mismatch.
The non-HTTP parser continues rejecting unsupported revisions directly. Neither
path adds the retired initialization handshake or protocol-level sessions.
