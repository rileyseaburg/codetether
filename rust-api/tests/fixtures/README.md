# Python compatibility fixtures

`session_merge.json` contains ten cases captured from
`_merge_sessions_with_database` and its actual timestamp/sort helpers in
`monitor_api.py`. The database lookup was replaced with a deterministic in-memory
list. Cases cover source overrides, summary merge, duplicates, empty sources,
invalid/missing IDs, and representative timestamp forms. No database was used.

`session_pages.json` contains 75 cases captured from the nested query-matching
and pagination helpers in `monitor_api.py::list_sessions`, including the outer
endpoint's limit/offset clamps. Cases cover textual and numeric sorting, mixed
sort-key errors, summary tags, Unicode queries, no results, offsets, and limits.
They do not cover source merging or network/database access.

`token_counts.json` contains 11 cases captured by extracting and executing the
`TokenCounts` dataclass from `a2a_server/token_billing.py` on 2026-11-22. Expected
fields, totals, and recordability come from that class and the service's existing
eligibility condition. No database or payment service was called. These fixtures
cover valid nonnegative integer inputs; Rust's stricter rejection of malformed
counts is tested separately.

`worker_message_content.json` contains 17 synthetic cases captured on 2026-11-22
by extracting and executing `_extract_message_content` from the AST of
`monitor_api.py::sync_session_messages`, with Python's standard `json` module.
It covers explicit-content precedence, text-part concatenation, alternate info
content, Unicode and control whitespace, structured fallback JSON, malformed
shapes, and both object and sampled-array worker-registry suppression. No server,
database, or external service was used. Numeric formatting is covered separately
by `worker_numeric_content.json`.

`worker_numeric_content.json` contains 530 raw JSON input strings with expected
content from that same Python extractor. Inputs retain their original number
spelling until Python parses them. Cases include negative zero, noncanonical
exponents, arbitrary-precision integers, subnormals, overflow/underflow, and 512
deterministically sampled finite IEEE-754 values (seed 234987). This checks Rust's
normalized fallback text against Python's parsing and JSON serialization.

`worker_message_records.json` contains 29 cases captured by extracting the same
handler's nested field extractors plus `_normalize_model_value` and
`_normalize_iso_timestamp`. Inputs include role/model fallback, explicit null
tokens/tools, unusual model identifiers, and timestamp strings, booleans,
seconds, milliseconds, negative fractions, and out-of-range numbers. The expected
records precede database timestamp parsing; invalid strings are intentionally
still present at this projection stage.

`errors.json` was captured on 2026-11-22 from the then-current working copy of
`a2a_server/a2a_errors.py`, using its real error constructors, `to_jsonrpc_error`,
`to_problem_details`, and `to_http_response` methods. No network or database was
used. Inputs contain only synthetic identifiers and messages.

The 405 cases cover all 15 error classes, nine data variants for each class,
and three request IDs (null, Unicode string, integer above JavaScript's exact
integer range). Data variants include each constructor's default, null, false,
zero, negative floating-point zero, empty array/object/string, and a nonempty
object. Timestamp generation was fixed to `2026-11-22T12:00:00+00:00`; the
instance was `/v1/tasks/fixture`.

The Rust tests consume these captured values directly, without Python or
third-party dependencies. They prove formatter and registry compatibility for
these cases. They do not prove parity of every Python error constructor or
exception-conversion decorator, nor of the separate root JSON-RPC handler.

The source blob hash for `a2a_errors.py` at capture was
`762d4c5327150352c350fc6ee19495d5636c3b44`. The unused Python module has
been removed; its source remains in Git history. These checked-in fixtures
remain the regression baseline for `src/protocol/errors/` and require no
Python installation or fixture regeneration.

`root_rpc.json` was captured from `JSONRPCRequest`, `JSONRPCResponse`, and
`JSONRPCError` in `a2a_server/models.py` (source blob
`7c6c791212a62dddaa2739853406f3e500c36182`). The response model calls match
`server.py`'s `_create_success_response` and `_create_error_response`.
It covers 20 request model cases, 16 success envelopes and 16 error envelopes.
The fixtures retain nulls within user result dictionaries and error data while
omitting null top-level response fields, as the current Python models do.
These are model-level fixtures, not evidence of a running HTTP endpoint.

`wire_models.json` was captured from `FileContent`, `Part`, `Message`, `Artifact`,
and `TaskStatusInfo` in the same Python source blob. It contains 393 cases:
225 accepted and 168 rejected. It includes default and explicit-null fields,
invalid field types, aliases and alias precedence, nested models, legacy parts,
Unicode content, empty collections, and 100 seeded random finite float bit
patterns used as legacy text content. Accepted output was produced with
`model_dump(by_alias=True, exclude_none=True)`.

`src/protocol/models/legacy_printable.rs` records the 712 maximal consecutive
ranges for which Python's `chr(codepoint).isprintable()` is false across
`0..0x110000`. The reference interpreter uses Unicode 15.0.0. This table retains
the original legacy string representation without a runtime Unicode library
or Python process. These compatibility fixtures do not certify other Python
model classes or the full operational Task model.

`tasks.json` captures 177 cases from the operational `Task` model, including
`model_dump(mode='json', by_alias=True, exclude_none=True)` and `a2a_dict()`.
The created/updated default factories were fixed to naive UTC
`2026-11-22T12:00:00.123456` for reproducible fixtures. Tests explicitly inject
that clock value; production defaults use the system clock. The fixtures include
the existing A2A projection's trailing `Z`, including when the stored timestamp
already has an offset. They preserve current behavior rather than certifying
that representation as a new timestamp format.

`timestamps.json` captures 288 `TypeAdapter(datetime)` conversions using the
same reference environment. Both `datetime.isoformat()` and the JSON serializer
are recorded because explicit UTC uses `+00:00` in the former and `Z` in the
latter. The fixtures also preserve the reference implementation's different
handling of numeric-float and decimal-string negative epochs. Coverage includes
calendar boundaries, 120 seeded random epoch values, and oversized values.
No Python interpreter is needed to run any Rust fixture tests.

`task_rpc_dump.json` captures 58 accepted cases from `tasks.json` using
`Task.model_dump(mode='json')`, the default serializer used by the Python
`tasks/get` and `tasks/cancel` response models. Missing creation/update timestamps
were explicitly set to `2026-11-22T12:00:00.123456`. These outputs retain nulls
and use field names rather than aliases, unlike the existing wire fixtures.

`policy_input.json` captures 60 `_build_input` results for synthetic authenticated
user contexts. Both default roles were fixed to `editor` and the known roles to
`admin`, `a2a-admin`, `operator`, `editor`, and `viewer` during capture. It covers
authentication-source precedence, empty and explicit roles, Keycloak plumbing
roles, and contexts with and without tenants. No live credentials are included.

`sessions.json` captures six synthetic `KeycloakAuthService._deserialize_session`
and `UserSession.to_dict()` pairs with fixed timestamps, role lists, and tenant
contexts. Token values are synthetic. The expected public outputs exclude the
stored access and refresh tokens.

`keycloak_policy.json` captures nine `issuer_for_realm` cases and 36
`allowed_audiences`/`audience_allowed` cases. Environment values were supplied
explicitly during capture. Claims use synthetic, correctly typed audiences;
malformed-value rejection is covered separately as a stricter native behavior.

`rs256.json` contains a synthetic compact JWT, its exact signing input, decoded
claims, and public JWKS. A temporary 2048-bit RSA key was generated with OpenSSL;
the token was signed and independently verified with `openssl dgst -sha256`
before capture. The private key was discarded and is not in the fixture. These
tests now verify parsing, key selection, and the native RS256 signature check.

`github-app-session.json` contains two synthetic GitHub App JWT signing inputs
at Unix seconds 1000 and 4570, their signatures, compact tokens, and a public
JWKS. A temporary 2048-bit RSA key signed them using OpenSSL SHA-256/PKCS#1 v1.5;
each signature was independently verified before capture. The private key was
discarded. OpenSSL is a fixture-generation tool, not a runtime or test dependency.

`rs256-verification.json` was generated with Node's built-in OpenSSL-backed
crypto module using temporary 2048-bit (exponent 3), 4096-bit, and 8192-bit
(exponent 65537) RSA keys. Only public keys and synthetic signed messages are
retained. Valid signatures use `crypto.sign` with SHA-256 and PKCS#1 v1.5.
Malformed padding, block-type, digest-identifier, digest, and trailing-octet
cases use a raw private RSA operation on deliberately invalid encoded messages;
the generator independently checked that `crypto.verify` rejected them.
Each key also includes a signature equal to its modulus, which must be rejected
before modular exponentiation. These are interoperability and rejection tests,
not an independent audit of the native cryptographic implementation.

`resume.json` captures 55 `stream_epoch.decide_resume` decisions for canonical
unsigned cursor IDs and empty/invalid inputs, against five replay-window states.
The native implementation intentionally does not reproduce Python integer
coercion of signed, whitespace-padded, or underscore-separated sequence values.

`agent_cards.json` contains 355 synthetic cases captured from `AgentCard` in
`a2a_server/models.py` (blob `7c6c791212a62dddaa2739853406f3e500c36182`).
It records `model_validate`, `model_dump(mode='json')`, and
`model_dump(mode='json', by_alias=True, exclude_none=True)`. Cases cover top-level
field types, boolean coercion, aliases, nested interfaces/skills/signatures,
legacy authentication, security-scheme selection, and all four OAuth flow
schemas. Only Pydantic ValidationError is classified as invalid input. Capture
used the local Python environment offline, with no services or real credentials.
These fixtures are historical evidence for the retired card codec, not current
acceptance criteria. A2A 1.0 card and registry tests now exercise the replacement
format. Neither fixture set establishes signature or token verification.

`broker_events.json` contains 60 outputs captured by calling the actual
`MessageBroker.publish_message` and `publish_task_update` methods with an
in-memory `publish_event` recorder. `message_broker.py` source blob:
`7b69517defa1633488f800975240df3155e44ff6`. The broker's UTC clock was fixed to
`2026-11-22T12:00:00`. Inputs include the 12 accepted Message cases from
`wire_models.json`, plus all eight task states, both final flags, and absent,
empty, and supplied status timestamps. Capture was offline with synthetic agent
names; Rust tests publish each fixture through a private Redis instance and
compare both global and event-specific deliveries.

`rule_predicates.json` captures 441 filter and 64 threshold cases from
`ProactiveRuleEngine._matches_filter` and `_evaluate_threshold_condition` in
`a2a_server/rule_engine.py` (blob
`c6d0d67da0b7271001d634c9e28739b99053c31f`). Those two methods were extracted
with Python's AST and executed without importing the service or database layer.
Cases cover absent/empty/invalid filters, missing values, list alternatives,
recursive values, boolean/numeric equality, integers beyond float precision,
and threshold comparisons/fallbacks. These are predicate fixtures; they do not
verify scheduling, cooldown persistence, tenant isolation, or dispatch.

`routing.json` records 96 complexity, 114 tier-limit, and 112 runtime-capability
cases from `a2a_server/task_orchestration.py` (blob
`7db65e23ed6f01c89e3d2c331a205aef603c4dae`). It calls `_infer_complexity`,
`_resolve_model_tier`, `required_runtime_capability`, and
`ensure_required_runtime_capability` directly. Scoring environment overrides
were removed in the capture process to exercise the default thresholds. Cases
cover Unicode prompt lengths and boundaries, file counts, explicit overrides,
nested metadata, conflicting limits, persistent task types, and preservation of
caller capabilities. No task was created and no model endpoint was contacted.

`routing_selection.json` records 156 complete routing decisions and enriched
metadata outputs, plus 38 model-reference normalization cases. Capture used
`orchestrate_task_route` from `task_orchestration.py` (blob
`7db65e23ed6f01c89e3d2c331a205aef603c4dae`). Its lazy model resolver was supplied
by AST-extracting the actual `resolve_model` function and `MODEL_SELECTOR` data
from `agent_bridge.py` (blob `af44c87428360f014bdcf2688ed7cb9c8c685acb`), avoiding
imports of runtime services. Three explicit environment configurations exercised
manual, personality, and automatic tier selection. No external models or workers
were contacted. The bundled `src/routing/selectors.json` contains that same
legacy selector map, not a recommendation of currently available models. The unused
Python resolver and map have also been retired; all 28 entries were compared
with the native map and matched exactly before removal.

The exact captured `task_orchestration.py` source has been retired along with
its duplicate Python tests. These fixtures remain the compatibility evidence;
`routing_selection` additionally verifies reasoning-qualified model references
through selection and enriched task metadata.

`dispatch.json` contains 155 captured `bridge.create_task` argument sets (or
pre-creation errors) from `dispatch_cron_task` in `cron_dispatch.py`, blob
`3d61ea46ee53762008eb3c25f1fe7d463d824b73`. The real helper functions and
orchestration policy ran with default routing configuration. An in-memory bridge
recorded arguments and raised a sentinel before any creation or notification.
Cases cover template field types, defaults, manual/cron/rule modes, preserved
metadata, priorities including Unicode digits, and model selection. The native
decimal digit table comes from Python Unicode 15.0.0. These fixtures do not prove
that dispatch has committed a task or notified a worker.

`routing_config.json` captures 49 configuration snapshots using the Python
routing module's `_env_int`, `_env_bool`, `_tier_model_map`, and
`_parse_json_env_dict` helpers (source blob
`7db65e23ed6f01c89e3d2c331a205aef603c4dae`). Only the capture subprocess's routing
settings were changed. Cases cover defaults, malformed values, Unicode decimal
scores, map normalization, and normalized-key collisions. Additional native
tests cover diagnostic redaction, large-score comparison behavior, and the
intentional rejection of duplicate raw JSON keys.

`worker_routing.json` records 182 notification decisions from
`WorkerRegistry.get_available_workers` (`worker_sse.py`, blob
`683738eb5c9366fd250cb87a6b291adacca87a81`), executed via AST extraction with
synthetic connected workers and an explicit ownership lookup result. It covers
busy/target filters, global and pending workspaces, clone bootstrap, registered
workspaces, persistent-worker exceptions, and capability requirements. Twelve
additional cases call `normalize_capabilities` from `worker_claim_routing.py`
(blob `259d36a363c90016d7b9d0242d013aca7943105e`). Clone helpers come from
`task_routing.py` (blob `efced68a1faef67bbaf1b02bd47b543b0829196e`). No workers
were connected, no tasks claimed, and no database queried during capture.

The captured `task_routing.py` helper has been retired. Native worker-routing
tests retain clone bootstrap and target-matching coverage through this fixture.

`persona_scoping.json` captures 64 valid combinations of profile restrictions
from `WorkerRegistry._enrich_task_with_persona_scoping` (`worker_sse.py`, blob
`683738eb5c9366fd250cb87a6b291adacca87a81`). The method ran via AST extraction
with a synthetic database module returning explicit rows; no database connected.
Cases distinguish SQL NULL, empty arrays, populated arrays, and JSON-encoded
arrays. The source task was checked for nonmutation. Native failure tests
intentionally differ from Python's permissive missing/failed lookup behavior.

`transient_retry.json` captures 220 cases from `transient_retry.py` (blob
`1334a2429a879d68744bf7e30c19f9c6905a092f`). It calls the actual classifier,
attempt-budget, metadata, resume-target, and backoff helpers in a subprocess
with explicit retry settings. Cases cover every permanent/transient pattern,
permanent precedence, statuses, numeric/string attempt counters, disabled and
invalid limits, derived versus resumable sessions, and Unicode error summaries.
No task was retried. Native tests additionally bound large backoff inputs and
reject nonfinite attempt counters.

The captured Python module and its duplicate tests have been retired. Keep this
fixture and source-blob reference as compatibility evidence. Native regressions
also retain the observed provider-error examples and check session continuity
across repeated retries. The PostgreSQL test
`transient_release_requeues_atomically_with_session_and_budget` replaces the old
Python scratch-row SQL probe using the production Rust release transaction.

`worker_release.json` contains 64 Pydantic `TaskReleaseRequest` cases and 30
session-persistence branch cases from `worker_sse.py` (blob
`683738eb5c9366fd250cb87a6b291adacca87a81`). Capture extracted the request class
and `_persist_release_session_id` function, supplied synthetic transcript query
results, and recorded requested metadata patches without executing SQL. It
covers request defaults/types/extra fields and preservation of an existing
transcript session when a worker reports a different session. Native tests
add ownership, task binding, lookup failures, and release-to-retry composition.

`time_gates.json` contains 60 worker-freshness decisions from
`worker_claim_routing.db_worker_recent` and 24 cooldown decisions from
`ProactiveRuleEngine._try_trigger_rule`. Source blobs are
`259d36a363c90016d7b9d0242d013aca7943105e` and
`c6d0d67da0b7271001d634c9e28739b99053c31f`, respectively. Capture fixed the clock
at `2026-11-22T12:00:00Z`, supplied synthetic database rows, and stopped rule
execution at dispatch. It exercised positive/zero/negative limits, exact
cutoffs, offsets, naive timestamps, future times, and heartbeat fallback.
No database writes or task dispatch occurred.

`execution_tasks.json` captures 113 database-row conversions/persistence payloads
and 35 status updates from `agent_bridge.py` (blob
`af44c87428360f014bdcf2688ed7cb9c8c685acb`). Capture extracted AgentTask,
AgentTaskStatus, and the actual bridge conversion/save/update methods, fixed UTC
at `2026-11-22T12:00:00`, and replaced database writes/notifications with local
recorders. Tests explicitly adjust the expected `worker_id`: Python's row
converter drops it, while Rust retains the authoritative row value. All other
captured fields are compared unchanged. No production task was touched.

`base_schema.json` captures all 69 calls to `conn.execute` from
`a2a_server.database._init_schema`, executing only its AST with a recording
connection, fake pool, and logger. No database or application imports were used.
Source SHA-256: `10c8c0db3ba24e0b7dc2051d21e5f92d36a8895a142473ae60625d99d7c1163a`.
The Rust SQL artifact retains statement order and text after dedent/trim, wraps
eight legacy renames in column-presence checks, and appends the tracking table
from `db_run_migrations`. Unlike Python's blanket exception suppression, a
rename conflict or other SQL failure must propagate. Fixture comparison verifies
extraction fidelity, not execution against PostgreSQL.

The Python initializer has now been removed. Its final 69 recorded statements
were compared with this fixture and matched exactly. Remaining Python services
delegate initialization and numbered migrations to `codetether-migrate --json`.

`cron_resources.json` captures `_build_cronjob_body` and `_cronjob_name` from
`a2a_server/knative_cron.py` (SHA-256
`66c6ce87534f58503e627356010cfda06589755731d8b0b0f3eb60802609167d`).
Only those methods and `_env_str` were compiled from their AST, with a cleared,
synthetic environment and fake token. No Kubernetes/database imports or network
calls occurred. Cases cover 29 configurations and 16 resource names, including
Unicode input and SHA-1 block-padding boundaries. The private SHA-1 implementation
exists only to preserve existing object names and is not used for authentication.

`cron_runtime.json` captures 64 backend-selection and 96 namespace-resolution
cases using the original Python functions compiled from AST, a cleared synthetic
environment, and a recording tenant lookup. The source Git blob hashes are
`aa684a772a100fb65a6e90e3ca5efd1db1058e29` (`cronjobs_api.py`) and
`cd8fa4cffb3b1277b17a3e770453e08d44f0d994` (`knative_cron.py`). No application imports,
database calls, or cluster access occurred. Lookup-call observations are captured
as well as results, so disabled tenant-namespace mode cannot accidentally perform
an external lookup. The Rust lookup boundary takes an already-validated optional
namespace string; validation of database row types remains with its adapter.

`conversation_resume.json` captures eight executions of the original
`monitor_api.resume_session` handler (Git blob
`607d957e6a70ac4f0f4b91e22de7a88c2c894802`) compiled without its route decorator.
The workspace/bridge, message database, worker cache, monitoring, UUIDs, clock,
and routing call are replaced with deterministic offline fakes. Routing returns
the input metadata and a fixed model reference; routing algorithm parity is
covered separately. These captures verify task submission fields and generated
user messages, not authentication, persistence, or live agent requests.

`conversation_records.json` contains 34 session and 35 message conversions from
`database._row_to_session` and `_row_to_message` (Git blob
`320eac2f75c4959bb5e073c1573f88d553bea4a4`). Only those functions were compiled
from AST with the JSON module; input timestamp strings were converted to Python
datetime objects to simulate database rows. No database access occurred. Cases
cover encoded JSON/nulls, missing columns, legacy workspace names, and timestamps.
Rust additionally validates identifiers and preserves session tenant ownership
privately for access resolution, without changing the public response shape.

`transcript_html.json` records ten complete HTML outputs from the original
session-view renderer and redaction helpers, compiled from AST without server
imports (source Git blob `72a33646774c625d8e0ee20292c40700fe7d2daf`). Inputs include
Unicode, HTML metacharacters, nested credential fields, absent messages, legacy
repository labels, and template-looking text. The Rust static HTML template is
extracted from that renderer's final format string. Signed-link validation is
not exercised or implemented by these presentation tests.

### Retired root JSON-RPC fixtures

`root_rpc.json` and `task_rpc_dump.json` remain as historical captures, but are
no longer active acceptance tests. The clean A2A 1.0 cutover removes the old
root request/response codecs and snake-case task RPC projection. Current wire
behavior is covered by `protocol::v1` codec/dispatcher tests and Redis/HTTP
integration tests. Broker message storage encoding remains independently tested.

`keycloak-verification.json` contains independently signed synthetic access-token
cases generated with Node's built-in OpenSSL-backed RSA/SHA-256 implementation.
The private keys were discarded. Cases keep a valid signature while changing
issuer, audience, expiry, not-before, subject, token type, or confirmation claims.
A second public key with the same key ID tests signature rejection without
confounding key lookup. Test timestamps are explicit and deliberately unrelated
to the machine clock. These fixtures exercise the combined verifier; they do
not establish live Keycloak login, refresh, or tenant authorization.

`keycloak-http.json` contains synthetic RSA-signed bearer tokens for the actual
HTTP authenticator. Node's built-in crypto generated the signatures; private
keys were discarded. The valid fixture deliberately carries forged top-level
tenant, role, workload and authentication-source fields in addition to its
signed realm role, testing that only the explicit normalized fields and database
mapping establish context. Its distant expiry allows real server-clock tests;
it is not a credential for any live identity provider.

`workspace_events.json` contains 30 dashboard event contract cases frozen from
`a2a_server/monitor_api.py` functions `transform_agent_event` and
`_parse_agent_output_line` at commit `f3dedd44`. Inputs are synthetic; expected
objects were generated by executing only those two extracted function ASTs
with Python's JSON and typing modules. Agent cases compare normalized payloads;
worker cases compare SSE event names and parsed JSON data. Runtime Rust tests
consume the static fixture without Python.

`external_metadata.json` is a hand-written forgery fixture, not captured Python
output. It includes all reserved keys from `task_metadata_trust.py` (blob
`5af29252d53daad4b75699f7efd0897e58610967`), the original test's forged
automation/identity fields, and arbitrary user metadata. Native REST creation,
MCP creation, and MCP message preparation reject these extra fields entirely;
this is intentionally stricter than the retired Python sanitizer's selective
stripping. These parser tests do not establish live authorization or dispatch.
