# Rust API consolidation

Status: Rust is the local development API; full application cutover remains
incomplete. See `rust-api/README.md` for executable startup limitations.

The owner authorizes a complete lift-and-shift: there are no current users
requiring a rolling migration. Target a single Rust application cutover, not a
long-lived Python/Rust deployment. Coordinated changes to the UI, worker,
development commands, and deployment configuration may break obsolete internal
contracts. Compatibility aliases are only necessary when a retained consumer
still uses them.

Remove superseded Python implementations, imports, tests, and runtime packaging
as their Rust replacements become executable. Unused code can be removed after
reference checks. A helper or fixture alone does not replace a running service.
The cutover must still preserve stored data and enforce tenant isolation,
Keycloak user authentication, SPIFFE/SPIRE workload identity, and authorization.
The absence of users removes rollout constraints; it does not justify claiming
unimplemented functionality works.

Prioritize wiring the shared Rust runtime into the executable, resolving its
credential and persistence boundaries, and exercising UI login and a complete
worker task lifecycle. Then switch development/deployment entry points and
remove the Python runtime. Port remaining required services and tooling without
building a permanent compatibility layer. The no-third-party-Rust-libraries
constraint remains in effect.

The unused Python `_db_task_claimed_by_worker` and `_active_task` helpers have
been removed along with their obsolete test references. The live worker release
check and Forgejo inbox paths remain; all 41 affected worker-claim, Forgejo
webhook, and delivery-retry tests pass. This is dead-code retirement, not a claim
that those production services have cut over to Rust.

## Recovery daemon cutover

The Python `task_reaper.py` and its server lifecycle hooks are removed. Rust
manual and scheduled recovery share the tenant-authorized sweep, including
worker/lease freshness checks, checkpoint deadlines, bounded retry, and durable
failure email handoff. Enable scheduled recovery explicitly with
`CODETETHER_TASK_REAPER_ENABLED=true` and `CODETETHER_SERVICE_TOKEN_FILE`.

This removal does not complete GitHub App migration: the old daemon invoked a
Python terminal hook for failure comments. A Rust GitHub completion path remains
required. There is no Python recovery fallback during the direct cutover.

## Remaining shared dispatch callers

The Python ordinary task-claim endpoint and its separate task/run lease writers
have been retired in favor of Rust execution claims. Extended claims, heartbeat,
resume, progress reads, and durable SSE discovery are also Rust-owned.

The Python `persistent_worker_pool` module still serves task producers in
`monitor_api`, Forgejo automation/webhooks/controls, post-clone follow-ups,
GitHub App and comment workflows, and Temporal activities. GitHub App automation
has no corresponding Rust implementation yet. These callers must be ported or
explicitly retired before deleting the shared admission/dispatch module.
Python release mirroring and the release endpoint are now removed. GitHub
terminal follow-ups still require Rust implementations. Generic post-clone
admission now commits with Rust completion, and configured Forgejo bindings follow
the journaled child. Post-clone finite-Job routing uses the configured tenant,
repository, and workspace scopes before committing the child. Do not equate
removing the release path with completing the worker lifecycle cutover.

## Persona catalog reads (2026-11-23)

The shared runtime now serves GET /v1/agent/worker-profiles and detail lookup
by profile ID or slug. Both require a verified tenant identity and OPA
workers:read. Visibility is limited to the current tenant's profiles plus
builtin profiles whose tenant_id is NULL. A foreign profile marked builtin
does not become globally visible; unowned non-builtin rows are also excluded.
Exact IDs take precedence over slug matches.

Lists support builtin_only, limit (1–200, default 200), and offset, with stable
builtin/name/ID ordering. Caller-selected tenant_id and user_id filters are
rejected. Detail requests reject query parameters. JSON arrays such as
capabilities and allowed tools remain typed. SQL caps each selected page at
1,000,000 JSON bytes before decoding, and the final response is capped at 1 MiB;
oversized profiles/pages return 413 rather than being truncated.

PostgreSQL HTTP coverage checks anonymous access, tenant visibility, ID/slug
lookup, pagination, filter validation, and response bounds.

Persona writes now support POST collection, PATCH by ID, and DELETE by ID.
They require workers:write or workers:delete; ownership comes from the verified
identity and builtins cannot be edited or deleted. IDs, tenant/user ownership,
and builtin flags cannot be set through the request body. Slugs are bounded
lowercase letters/digits/dashes/underscores. Capabilities and access-scope fields
accept bounded string arrays; nullable model references and access scopes can
be explicitly cleared. Existing database defaults initialize omitted fields.

Writes use bound values and whitelisted column names, lock existing custom
profiles by tenant, and confirm commit before returning success. Global slug
conflicts return 409. Uncertain commits retain the profile ID. Response limits
are checked before commit so an oversized updated profile is rolled back.
The integration test covers creation defaults, field validation, protected
profiles, slug conflicts, nullable patches, and deferred create/update/delete
failures.

POST /v1/agent/workers/{worker_id}/profile now assigns a profile ID or clears it
with profile_id=null. The authenticated tenant and workers:write permission
scope the operation. Only tenant-owned workers and tenant-owned or shared
builtin profiles are eligible; foreign and missing references return 404.
The transaction locks the profile before updating the worker, matching profile
deletion's lock order. Confirmed commits return the persisted assignment;
uncertain commits retain both requested IDs for inspection. PostgreSQL tests
cover assignment, repeat clearing, scope rejection, failed commit rollback,
and deletion of a referenced custom profile clearing the worker's foreign key.
Standalone startup still remains unfinished.

## Measured health metrics (2026-11-23)

The native health sweep now executes metric checks as well as task_queue
checks, using one tenant-scoped task-count query per bounded batch. Supported
metric_name values are pending_tasks, stuck_tasks (running for more than five
minutes), and error_rate. The rate is failed/(completed+failed) over the tenant's
stored tasks, excluding cancelled and in-progress tasks; it is not a rolling
window or an HTTP error rate.

Optional numeric threshold_min and threshold_max are inclusive healthy bounds.
Absent/null bounds are unbounded. Non-numeric/non-finite or inverted bounds,
unknown keys, unknown metrics, and an error rate with no terminal samples
produce a failed check. This replaces the Python metric placeholder's
unconditional healthy result with actual measurements.

Results, next-check times, and consecutive-failure counters commit before
publication. Existing owned health workers and health-to-rule pipelines use
the expanded sweep without a separate unscoped execution path. PostgreSQL
coverage checks scope, exact bounds, rate exclusions, invalid configuration,
missing samples, commit rollback, and post-commit delivery.

HTTP and arbitrary database-query probes remain unimplemented in Rust.
The standalone API and monitor startup have not cut over from Python.

## Rule creation and complete CRUD path (2026-11-23)

The shared Rust runtime now supports POST /v1/proactive/rules alongside its
existing list/detail/history/update/delete endpoints. Creation requires name,
trigger_type, trigger_config, and action; defaults are enabled=true,
cooldown_seconds=300, and an empty description. IDs are generated by the server,
and tenant/user ownership comes from the verified identity rather than body
fields. The endpoint applies proactive:write, tasks:write, and workspace access
checks, then rechecks workspace tenant/path ownership inside the transaction.

Cron rules validate the expression and timezone and store their first future
UTC deadline. Event rules require an event type and an optional object filter.
Threshold rules require an owned health check and valid declarative
condition/consecutive settings. Unknown trigger keys and caller-supplied
ownership, counters, and IDs are rejected. Event/threshold validation is shared
with configuration updates.

Creation returns 201 only after confirmed commit. An uncertain commit returns
the generated rule ID for reconciliation. PostgreSQL HTTP tests exercise all
three trigger types, defaults, protected fields, foreign scope, invalid
configuration, read-back, and deferred commit rollback. These routes complete
the shared runtime's rule CRUD surface; standalone application authentication,
startup, and Python retirement remain separate unfinished cutover work.

## Owned cron worker (2026-11-23)

The shared runtime can start one periodic cron worker per explicitly authorized
workspace. Startup verifies automation/task permissions and workspace access;
each bounded page re-verifies the live identity, its original tenant, current
OPA authorization, and durable workspace ownership. Continuations drain across
ticks before scanning again from the start. Newly due earlier IDs are picked up
on the next traversal.

The worker reports committed dispatches, invalid-rule and publication counts,
its current cursor, and uncertain attempt IDs. It halts on authorization or
infrastructure errors and uncertain commits; callers must inspect and reconcile
uncertain IDs before restarting. Status is in memory, while scheduled deadlines,
tasks, runs, and audit records remain in PostgreSQL. Shutdown interrupts interval
waits and joins the owned thread. This worker is available to runtime startup;
the standalone executable still needs its authenticated application wiring.

The isolated PostgreSQL test covers bounded page draining, duplicate starts,
invalid options, denied workspace/startup access, live revocation on an empty
queue, deferred commit failure with retained IDs, and interruptible shutdown.

## Native cron evaluation and dispatch (2026-11-23)

The dependency-free cron::schedule module parses five-field deterministic
schedules and calculates the first UTC minute strictly after a timestamp.
Supported syntax includes numeric/name lists, inclusive ranges, range/star
steps, Sunday 0/7, and hourly/daily/weekly/monthly/yearly aliases. Restricted
day-of-month and day-of-week fields use OR semantics; a wildcard day field
retains the other field's restriction. These rules were checked against
[Cronie's upstream crontab(5)](https://github.com/cronie-crond/cronie/blob/master/man/crontab.5).

The search skips nonmatching days and is bounded by one complete Gregorian
400-year cycle or the supported year-9999 boundary. Invalid expressions and
impossible calendars return explicit errors. Random ranges, command fields,
@reboot, seconds/year fields, and croniter-specific L/#/? extensions are not
silently reinterpreted.

Named zones and recurring DST are supported through the system TZif reader
described below. Cron configuration requires an explicit cron_expression and
an optional timezone (UTC by default); unknown keys, invalid zones, and
impossible schedules are rejected.

The shared runtime's rule edits validate this configuration and atomically
recalculate next_run_at when the configuration changes or the rule is enabled.
Metadata-only edits preserve the existing deadline.

Cron triggers also enter the existing authorized rule-page/dispatch path.
Discovery filters due rules by tenant and workspace. Dispatch rechecks the due
time under the rule lock and advances it in the same transaction as the task,
rule run, counters, and pending decision audit. Concurrent pollers cannot create
two tasks for one occurrence, even with zero cooldown. A cooldown skip advances
the schedule with its skip record; task/billing failure rolls the transaction
back so the occurrence remains eligible. Missed occurrences coalesce into one
dispatch, with the next occurrence calculated after trusted server time.

The isolated PostgreSQL fixture covers HTTP validation, schedule rollback,
re-enable behavior, concurrent cron dispatch, deferred commit failure,
cooldown advancement, malformed-rule isolation, and tenant-scoped discovery.
The owned periodic cron poller and rule creation are described above.
Standalone runtime cutover remains unfinished.

## Rule editing and deletion (2026-11-23)

The shared runtime supports PUT and DELETE /v1/proactive/rules/{id}.
OPA proactive:write/proactive:delete checks precede tenant-scoped row locking.
Edits cover name, description, enabled, cooldown_seconds, trigger_config, and
action. Unknown fields, explicit nulls, empty edits, wrong types, and invalid
integer bounds are rejected. Rule type, identity, counters, and prior run data
are not editable through this endpoint.

Changing an action requires an explicit codebase_id, tasks:write permission,
and authorized workspace access; durable tenant/path ownership is checked
again inside the transaction. Changing a threshold target requires an owned
health check. The dispatcher still validates conditions and action semantics
when executing. Cron changes use the native evaluator and store a new UTC
deadline atomically, as described above.

Updates serialize with rule dispatch and preserve execution counters and
last_triggered_at. Schedule changes also update next_run_at. Deletion cascades the rule's run rows but preserves dispatched tasks
and autonomous decision records. Success follows confirmed commit; uncertain
commit responses retain the rule ID for inspection.

PostgreSQL HTTP coverage checks validation, foreign rule/workspace/health-check
rejection, preserved execution state, deferred update/delete commit failures,
cascade behavior, and retained tasks/audits. The standalone application cutover
remains pending.

## Rule inspection HTTP API (2026-11-23)

The shared Rust runtime now serves GET /v1/proactive/rules,
GET /v1/proactive/rules/{id}, and GET /v1/proactive/rules/{id}/runs after
identity verification and OPA proactive:read authorization. Every query is
tenant-scoped. History locks and verifies its parent rule and filters child
run records by tenant, including inconsistent legacy rows.

Rule lists accept trigger_type and enabled filters; run lists accept status.
Pagination is bounded to 200 rows with deterministic timestamp/ID ordering,
and encoded responses are capped at 1 MiB. Invalid, duplicate, or unknown query
parameters are rejected. Foreign and missing IDs both return 404.

PostgreSQL HTTP coverage checks authentication, scoped detail/list/history
reads, mismatched parent/child tenants, filtering, pagination, input rejection,
and aggregate response limits. Creation, updates, and deletion are covered by
the mutation routes above.
The running Python routes remain until standalone application cutover.

## Owned health/rule scheduler (2026-11-23)

Runtime::start_health_rule_worker now owns a periodic health/rule pipeline for
an explicit tenant/workspace scope. It accepts a live identity verifier and
reauthorizes scope every cycle; continuation pages also reverify identity and
workspace access. The verifier is pinned to its original tenant, so a changed
credential cannot silently repurpose a running service.

The scheduler drains retained rule continuations before starting another
health sweep. Per-cycle check/page limits remain bounded. It exposes tick,
check, dispatch, failed-rule, publication, and notification counts plus pending
continuations and any uncertain attempt IDs. Authorization or processing errors
halt the worker for inspection. An uncertain commit never triggers a blind
retry. Generic event delivery errors remain counters, independent from task
creation. The ordinary health monitor and this pipeline are mutually exclusive
for a tenant within a runtime.

Stop and runtime shutdown join the worker and interrupt its interval wait;
in-flight database/publisher calls must finish. Status/stop return the retained
continuations. These are in memory, not a durable queue: callers must preserve
them before teardown, and crash recovery/durable scheduling still needs work.
The standalone server does not yet start this service.

The integration test covers multi-tick continuation draining without repeated
health checks, duplicate/conflicting starts, denied startup, revocation between
the health commit and rule dispatch, retained uncertain attempt IDs, and
interruptible shutdown with a one-hour interval.

## Bounded health-to-rule orchestration (2026-11-23)

Runtime::sweep_health_rules now runs a tenant's queue-health sweep and feeds its
committed results into the authorized rule-evaluation/worker-delivery path.
Callers explicitly select up to 16 authorized workspaces, up to 100 health
checks, a rule page size up to 100, and a total budget up to 100 rule pages.
The complete workspace scope is authorized before any health rows change;
rule pages independently reauthorize the caller afterward.

Health-event publication failures remain separate from rule execution. Rule
failures do not undo committed health results. Unfinished pages are returned as
continuations, with their workspace/check IDs and cursors; callers must retain
and drain them. An uncertain rule commit halts processing and returns both
the attempted IDs and the current continuation. Inspect the uncertain attempt
before replaying that page; the continuation is not a safe automatic retry.

Integration coverage exercises denied/full-scope authorization, committed
health visibility, event-publication failure followed by rule dispatch, page
budget exhaustion and continuation, no work before the next due time, and a
rule commit failure that preserves health state and prevents later dispatch.
This is a bounded control-plane operation: scheduling, durable continuation
storage, and connection to the standalone server still remain unfinished.

## Rules and health integration checkpoint (2026-11-23)

At implementation commit ae9ae3c3, both full reproducible checks pass:

- ./rust-api/check.sh check: 294 tests passed, zero failed, with the 12
  PostgreSQL tests intentionally deferred to the isolated database suite.
  Strict all-target Clippy and the offline zero-dependency guard also pass.
- ./rust-api/check.sh postgres: all 12 tests passed, covering five schema
  tests and seven PostgreSQL transport/runtime tests.

The runtime integration test now includes health-check CRUD, tenant-scoped
dashboard counts and decision history, owned queue-health monitors, atomic rule
dispatch, paginated rule discovery, and authorized worker notification.
These are expanded cases within the existing integration test, so the top-level
test count does not reflect the number of covered scenarios. Full logs for this
checkpoint are /tmp/rust-rules-full-check.log and
/tmp/rust-rules-full-postgres.log on the verification host.

This does not establish application cutover. Direct inspection confirms that
main.rs still exposes the migration/probe entry point, make dev still starts
run_server.py, and a2a_server still contains 251 Python source files. The shared
runtime requires a supplied credential verifier. Security transport/verification
integration, automatic event and health-rule wiring, cron evaluation, remaining
API/services/tooling migration, UI cutover, and Python retirement remain open.
The overall migration goal is incomplete.

## Authorized runtime rule evaluation (2026-11-23)

Runtime::evaluate_rule_page now connects native rule discovery and atomic
dispatch to the shared authorization and delivery paths. Each page verifies
identity, requires automation:write and tasks:write, and obtains workspace
write access through the existing sessions policy. Continuation cursors confer
no authority; permissions and durable workspace scope are checked again.

Committed rule tasks use the existing tenant/persona-scoped worker registry and
the shared execution-event publisher. Delivery rechecks worker ownership and
profile visibility. Worker notification counts/errors are reported separately
from generic publication errors; a notification failure does not suppress the
generic publisher or undo a committed task.

This is a control-plane method. The caller must independently authenticate the
event source; arbitrary event JSON does not establish tenant identity. Broker
subscription ownership and automatic health-result callbacks remain unfinished,
as does standalone authenticated startup.

Integration coverage checks denied roles, foreign workspaces/event tenants,
reauthorization of continuation pages, actual SSE delivery with persona scope,
and foreign-profile rejection while retaining generic publication.

## Bounded rule discovery (2026-11-23)

The native rule scanner now discovers and dispatches one page of event or health
rules for an authorized workspace. Each page rechecks durable workspace ownership
and path; health scans also require a tenant-owned, previously executed check.
Selection excludes disabled rules, foreign tenants, other workspaces, and other
trigger types/keys. Up to 100 rules are evaluated per call, with one extra ID
fetched to determine whether a continuation cursor is needed.

Callers carry the same trigger and returned cursor across pages. Malformed or
denied rules are reported by ID and do not starve later candidates. Each dispatch
rechecks conditions and ownership under its transaction. An uncertain commit
stops the page and returns the attempted rule/run/task IDs; the caller must
inspect those IDs before resuming. Pages are live keyset traversals, not a
cross-page snapshot or an exactly-once event delivery mechanism.

Integration coverage checks tenant/workspace exclusions, read-only/stale grants,
pagination past a malformed first rule, cooldown, health ownership, publication
errors, and stopping before later rules after an uncertain commit. Automatic
broker subscriptions and health-to-rule callback wiring remain to be integrated.

## Atomic event and health rule dispatch (2026-11-23)

The native rule dispatcher accepts a writable, authorized workspace binding and
an authenticated event tenant or health-check ID. It locks the tenant-owned
rule, rechecks workspace ownership/path, applies event filters or persisted
health conditions, and enforces cooldown under the lock. Matching work creates
the task, rule run, cooldown/counter update, and autonomous decision in one
transaction. Notifications occur only after commit. Task metadata is stamped
with the authoritative tenant, user, rule, and run IDs. Stable task/run IDs are
supplied before dispatch so uncertain commits can be inspected.

Health conditions use persisted results from the same tenant. The consecutive
failure threshold is enforced; the previous Python implementation ignored it.
Invalid expressions fail without dispatch, and missing result fields cannot
satisfy negative predicates. Event filters use typed JSON equality and optional
lists of accepted values. This intentionally removes Python's implicit equality
between booleans and numbers and its fallback to triggering on malformed DSL.
Supported comparisons remain field == value and field != value; no code executes.

Cooldown skips are recorded in agent_rule_runs. Created-task audit outcomes begin
pending and use the existing terminal-task settlement path. Failures roll back
all creation state; an outer dispatcher still needs to persist separate failure
attempts if desired. Cron scheduling and connecting health/broker callbacks to this dispatcher
remain unfinished. No Python rule
engine has been retired yet.

The PostgreSQL integration test and strict all-target Clippy pass. Tests cover
event filters, tenant/workspace grants, durable health predicates, consecutive
failures, invalid/missing predicates, disabled rules, exact cooldown boundaries,
metadata provenance, post-commit publication, full rollback on audit commit
failure, and two concurrent dispatches yielding one task plus one cooldown skip.

## Task-queue health execution in shared Rust runtime (2026-11-23)

The native task-queue probe executes bounded batches of due, enabled checks for
one authorized tenant. It locks due rows with SKIP LOCKED, counts that tenant's
pending tasks and running tasks older than five minutes, and records status,
result, consecutive failures, and next due time atomically. Threshold equality
is healthy; exceeded stuck limits take precedence over pending limits.
Malformed thresholds produce a failed check and advance its due time.
Other check types are left untouched.

Health events are emitted only after confirmed commit, retain the tenant and
check identity, and can use the existing Redis broker through Event::publish.
Publication failures are counted separately from committed probe results.
Delivery remains live pub/sub, not a durable outbox, and threshold-rule dispatch
is not yet connected.

Runtime::start_health_worker requires both automation:write and proactive:write
for the verified tenant. The runtime owns the thread, prevents duplicate starts,
supports status/stop, and joins it during shutdown. Interval waits are
interruptible. An uncertain commit halts polling until explicitly inspected
and restarted; callers must stop the service if its persistent grant is revoked.
The standalone server still needs authenticated startup wiring.

PostgreSQL integration coverage includes strict five-minute boundaries, foreign
task/check isolation, thresholds, invalid configurations, locked rows, bounded
batches, future/disabled checks, post-commit event visibility, failed publication,
rollback, authorization, duplicate start, shutdown, and halt on uncertain commit.
HTTP, arbitrary SQL, and custom metric probe execution remain unported.

## Health-check management in shared Rust runtime (2026-11-23)

The shared runtime implements create/list/get/update/delete at
/v1/proactive/health-checks. Every operation verifies identity and requires the
corresponding OPA proactive permission; all SQL is scoped to the verified tenant.
Creates persist the verified user, generate the ID, and set the initial due time.
Configuration edits preserve recorded results, failure counters, and due times.
Callers cannot change ownership, check type, or execution state through updates.

Configuration input is bounded to 256 KiB, with typed fields, a minimum ten-second
interval, and rejection of unknown fields and explicit nulls. Lists accept bounded
limit/offset and check-type/status filters, order deterministically, and cap the
encoded response at 1 MiB. Mutations return success only after confirmed commit;
an uncertain commit response includes the check ID for inspection. Oversized
responses abort before committing a mutation.

The PostgreSQL HTTP integration test covers create defaults and identity,
validation, foreign-tenant isolation, pagination, preserved execution state,
delete semantics, response limits, and deferred commit failures for all three
mutations. It and strict all-target Clippy pass.

Probe execution and process-health reporting remain separate, unfinished
integration work. Rule creation also still needs the native cron evaluator.
The standalone server has not cut over, so the live Python handlers remain.

## Proactive summary in shared Rust runtime (2026-11-23)

The authenticated GET /v1/proactive/status route now returns database counts
scoped to the verified tenant after OPA proactive:read authorization. A single
SQL statement gives a consistent snapshot; daily counters use midnight UTC.
Rule-run counts require both the run and its parent rule to belong to the
tenant, and iteration counts require tenant ownership of the parent loop.
Unknown query parameters (including tenant overrides) and request bodies are
rejected. Database/policy failures are reported as service errors, not empty
counts. The response currently contains only counts: process/service health
fields are not inferred from database rows and remain to be integrated.
This shared route is not a standalone server cutover and does not retire the
still-active Python route. The existing audit source constraint excludes both
marketing source names queried by the legacy counter, so that counter remains
zero with the bundled schema; expanding audit sources needs its own migration.

Targeted PostgreSQL HTTP coverage checks authentication, method/query rejection,
foreign records, mismatched parent ownership, old versus current-day triggers,
and counter changes. Strict all-target Clippy also passes.

## Loop lifecycle integration checkpoint (2026-11-23)

At implementation commit `3b7311e3`, both reproducible full check commands pass:

- `./rust-api/check.sh check`: 294 tests passed, zero failed, 12 PostgreSQL
  tests intentionally ignored. Strict all-target Clippy and the offline
  dependency guard pass. The crate still has no third-party normal, build,
  or development dependencies.
- `./rust-api/check.sh postgres`: all 12 isolated PostgreSQL tests passed
  (five schema tests and seven transport/runtime tests).

The shared runtime now owns authorized loop polling and uses its existing
persona-scoped worker notification path. Loop task/iteration creation and
dispatch audit records commit atomically. The native maintenance worker
handles daily budgets, missed completion feedback, and stale orphan iterations.
Terminal task changes settle pending audit outcomes within their transaction;
transient retries retain pending outcomes. Tests cover concurrent polling,
bounded recovery, locked rows, tenant separation, commit failures, preserved
costs, and actual event-stream delivery. The large PostgreSQL runtime test
contains these checks; the top-level test count is not the number of scenarios.

This is a component integration checkpoint, not a completed migration.
Source inspection still finds 251 Python application files, Python startup in
`make dev`, and probe-only routing in the standalone Rust executable.
Production Keycloak/SPIFFE verification, the TLS/system-service boundary,
standalone service startup, real worker/UI cutover, remaining integrations,
and retirement of the Python runtime remain required. The identity used by
the shared-runtime fixture is synthetic.

The check commands use disposable databases and the current worktree's SQL
migrations, including pre-existing migration edits outside this checkpoint
commit. They do not test against or modify the application database.

## Full integration checkpoint (2026-11-22)

At implementation commit `fb84809b`, both reproducible check commands pass:

- `./rust-api/check.sh check`: 293 passed, zero failed, 12 PostgreSQL tests
  intentionally ignored. Strict all-target Clippy and the offline dependency
  guard pass; the crate has no third-party normal, build, or dev dependencies.
- `./rust-api/check.sh postgres`: all 12 isolated database tests pass (five
  schema tests and seven native transport/runtime tests). These include copied
  executable migration packaging, migration failure before listening, ownership,
  transaction rollback, and native usage persistence.

Since the earlier checkpoint, the shared HTTP runtime gained routed task
creation, post-commit worker notifications, registered worker SSE subscriptions,
verified credential expiry bounds, durable pending-task discovery, and paginated
unfinished-run discovery. The runtime fixture verifies task submission and event
receipt over actual HTTP sockets, registration revocation, queue routing and
size limits, checkpoints, leases, and recovery discovery. Identity verification
in that fixture is synthetic; it is not a production authentication test.

Completion remains unproven and the migration remains active. Current source
inspection still finds 251 Python application files, Python startup in `make dev`, and probe-only routes in the standalone Rust executable. Production
Keycloak/SPIFFE verification, the permitted TLS/system-service boundary, real
worker/UI cutover, remaining background services/integrations, and Python
retirement are still required. The SQL checks use the current worktree, including
pre-existing migration edits that are separate from this checkpoint commit.

## Earlier worker lifecycle checkpoint (2026-11-22)

The implementation through `98699214`, with the Redis fixture directory fix,
passes `./rust-api/check.sh`: 287 regular tests passed, 12 PostgreSQL tests
intentionally ignored, strict all-target Clippy passed, and the dependency guard
confirmed no third-party Rust dependencies. `./rust-api/check.sh postgres` then
passed all 12 isolated PostgreSQL tests (5 schema and 7 native transport/runtime
tests). A parallel-test collision found during this check was fixed by adding a
per-process counter and collision retry to Redis fixture directory creation.

The [worker execution contract](rust-worker-execution.md) describes native claim,
renewal, checkpoint and completion behavior. Those operations are wired into the
shared HTTP runtime and tested with synthetic credentials. They are not yet
activated in the production executable. Source inspection still finds probe-only
CLI routing, Python startup in `make dev`, and 251 Python application files.
Production identity, real worker/UI integration, remaining services, and Python
retirement remain incomplete. The checks establish component integration, not
completion of the migration or production readiness.

## Historical verification checkpoint (2026-11-22)

At implementation commit `b87c2fae`, the complete default Rust test suite passes:
173 tests passed, none failed, and the two opt-in PostgreSQL tests were skipped.
Running those two separately against disposable PostgreSQL 16 databases also
passes. `cargo fmt --check` and strict library Clippy pass. The crate manifest
has no dependencies, and its lockfile contains only `codetether-api`.

This verifies the current implementation components, not completion of the
migration. Source inspection confirms that `src/app.rs` still exposes only
operational probes, returns 503 for readiness/A2A entry points, and does not wire
application routes. `make dev` still starts Python. Production identity
verification, PostgreSQL execution, application route wiring, background-service
parity, and removal of the superseded Python runtime remain required. The
system-library/service boundary for security and persistence is still unresolved.

Reproduce this checkpoint from the repository root:

```bash
cargo test --manifest-path rust-api/Cargo.toml
cargo test --manifest-path rust-api/Cargo.toml --test postgres_schema -- --ignored
cargo fmt --manifest-path rust-api/Cargo.toml --check
cargo clippy --manifest-path rust-api/Cargo.toml --lib -- -D warnings
```

The PostgreSQL tests require Docker and the locally available
`postgres:16-alpine` image; they create isolated temporary databases and do not
use the application database. These results include the current worktree's SQL
migration fixes, which are separate from this Rust implementation commit.

## Product boundary

CodeTether connects people, agents, tools, and execution hosts. Its core owns
discovery, routing, task/session continuity, access control, and observable
remote execution. Domain automation consumes that core rather than defining
the lifecycle of every user interaction.

This scope follows the original A2A/MCP server documentation and commits
`1c4b7bfa`, `8b0ba0b9`, `af879b6c`, `001a95b3`, and `82be869a`.

## Requested direction

Consolidate the core APIs into Rust and avoid third-party libraries. The user
explicitly confirmed that this restriction includes third-party dependencies,
not merely additional internal library crates.

The Rust agent remains its own repository. Consolidation must preserve the
browser, worker, MCP, and A2A contracts rather than changing the browser's
backend URL before compatibility is established.

Rust's standard library supplies TCP and threading, but not TLS, JWT signature
verification, JSON serialization, or a PostgreSQL client. Whether existing
system services/libraries may provide those facilities is still unresolved.
Do not silently interpret this constraint as permission to remove auth,
replace durable storage with memory, or implement new cryptography.

## Inspected implementation boundaries

Paths below are relative to the independent `codetether-agent/` repository.

| Concern | Current implementation | Migration requirement |
| --- | --- | --- |
| Server entry | `crates/codetether-agent/src/server/mod.rs` delegates to `codetether-server-runtime` | Identify one executable and lifecycle owner. |
| Routing | `crates/codetether-server-router/src/routes.rs` composes Axum routers | Existing runtime depends on third-party libraries; it is not already compliant. |
| Worker transport | `crates/codetether-server-router/src/workers.rs` exposes task stream, claim, release | Preserve streaming and claim/release semantics. |
| Agent tasks | `crates/codetether-task-api/src/http/agent_routes.rs` | Compare payloads, errors, storage, and authorization with Python before migration. |
| Sessions | `crates/codetether-session-http/src/lib.rs` exposes `/api/session` routes | Python-facing UI contracts are not proven equivalent. |
| Authentication | `crates/codetether-http-auth/src/middleware.rs` checks a configured bearer token | This middleware alone does not establish browser Keycloak token compatibility. |
| TLS | `crates/codetether-tls/Cargo.toml` depends on Rustls and AWS-LC | Requires an explicit permitted security boundary. |
| Browser client | Parent `web/src/lib/api/client.ts` and generated SDK | Preserve worker, workspace, task, and authenticated session behavior. |

This is a source inspection, not a complete route inventory or compatibility
certification. A matching route name does not establish matching semantics.

## Migration sequence

1. Resolve the permitted security and persistence implementation boundary.
2. Record request/response, authorization, storage, and streaming contracts for
   the login-to-worker/workspace-list browser path.
3. Implement that path in the selected Rust server with no disallowed
   dependencies. Preserve tenant isolation and existing stored data.
4. Verify real login, denied access, list results, disconnect/reconnect, and
   restart behavior before selecting Rust for those routes.
5. Migrate task submission, execution status, session continuation, MCP, and
   A2A through the same contract process.
6. Remove each Python handler only after its consumers use the verified Rust
   replacement. Remove the Python API process when no required routes remain.

## Completion evidence

- The selected Rust executable's dependency graph meets the agreed restriction.
- UI and API start together through the documented development command.
- Keycloak user login and workload identity remain distinct and verified.
- Workers register, receive work, report results, and reconnect correctly.
- Sessions and tasks survive restart with the existing persistence contract.
- Core clients no longer require the Python API process.

## Initial source inventory (2026-11-22)

`git ls-files '*.py'` identifies 12,088 Python files in the parent repository.
Of these, 11,612 are under `artifacts/`; those require an archival/runtime-use
audit, not blind deletion of historical evidence. The remaining 476 comprise:

| Area | Tracked Python files |
| --- | ---: |
| `a2a_server` | 250 |
| `tests` | 145 |
| `apps` | 23 |
| `scripts` | 20 |
| `agents` | 11 |
| `examples` | 10 |
| `codetether` | 4 |
| `chart` | 3 |
| `legacy` | 3 |
| `specification` | 2 |
| Root entry points / packaging | 3 |
| `docs` / `experiments` | 2 |

This tracked-file inventory does not include untracked Python files, separate
repositories, or Python snippets embedded in other file types. Those remain
in the completion audit scope.

## Implementation progress

`rust-api/` is the control-plane implementation in this repository; it has no
third-party dependencies and now has a loopback HTTP listener. JSON decoding/encoding
and the task-state transition matrix are implemented. The Python consumers
still use the original modules and must be migrated before they are removed.

The A2A error registry and formatters now have captured-Python fixture coverage
for all 15 error categories (405 cases). Root JSON-RPC request/response models
have a separate 52-case reference fixture. These preserve existing differences
between detailed A2A errors and the root handler. Domain error constructors,
exception adapters, HTTP dispatch, and security middleware remain outstanding.

File content, parts, messages, artifacts, and structured task status are now
implemented with 393 captured-Python acceptance/output cases. The JSON object
representation retains insertion order because the legacy part converter makes
that order visible when converting dictionary content to text. The operational
Task model and both its operational and A2A projections are now implemented
with 177 reference cases. Timestamp conversion has 288 reference cases,
including calendar boundaries and overflow. These models have not replaced
Python route handlers, persistence, lifecycle services, or dispatch yet.

The candidate binary now serves liveness and readiness probes without Python.
Readiness and A2A entry points remain unavailable (503) until the actual services
are connected; liveness alone is not evidence of API parity. The HTTP transport
has bounded request framing, chunk decoding, deadlines and a bounded worker pool.
Real-socket and executable tests cover the listener, overload, timeout, HEAD,
and framing behavior. See `rust-api/README.md` for current limits and exclusions.

Validation commands are in `rust-api/README.md`. Passing these component tests
does not establish runtime API, authentication, persistence, or worker parity.

The native local Redis component now implements task storage and atomic worker
claim/release with no third-party Rust dependencies. Tests use isolated Redis
processes to verify restart persistence, sixteen competing claimants, ownership,
legacy hash reads, credential/database selection, and preservation of unknown
fields. Artifacts and metadata use additive hash fields. Duplicate creation now
returns conflict rather than silently replacing a task. The adapter is not wired
into the HTTP application; PostgreSQL, notifications, and mixed-writer cutover
remain outstanding. Remote Redis TLS also awaits the system-library/service
boundary decision. Existing Python runtime code remains in place.

The task lifecycle service now publishes process-local status notifications
after confirmed storage changes, supports cancellation, and owns subscription
cleanup through dropped handles. Integration tests verify post-commit visibility,
task-scoped delivery, failed-update suppression, and subscriber panic isolation.
This is a synchronous callback adapter, not yet the async/SSE or cross-process
notification replacement; creation ID generation and HTTP wiring remain pending.

`tasks/get` and `tasks/cancel` now have a transport-independent Rust dispatcher
using the lifecycle service. It requires an explicit request-scoped access check
before storage access. Identity verification and OPA/tenant adapters still need
implementation before this can be wired into HTTP. The task response shape is
covered by 58 Python model-dump fixtures, including nested snake_case fields and
explicit nulls. Integration tests exercise reads, cancellation, denied mutation,
and invalid history parameters. Error text is deliberately redacted instead of
returning validation or storage exception details. This does not establish full
endpoint or security parity.

The native loopback HTTP client now supports the OPA Data API without third-party
Rust dependencies. The OPA adapter evaluates authorization, tenant, API-key scope,
and ownership rules and never grants permission on service errors or malformed
decisions. Integration tests run an isolated OPA process with the repository's
actual policies. These tests also establish that ownership denials can be
undefined rather than explicit false; both outcomes are non-permitting.
The Python tenant-check exception path can permit access when OPA_FAIL_OPEN is
false; that failure behavior is intentionally not reproduced. Verified identity
input construction, authoritative resource resolution, combined rule enforcement,
and production dispatcher wiring are still required. Existing Python enforcement
and the candidate listener remain unchanged.

Policy input normalization now matches 60 Python cases covering role defaults,
Keycloak plumbing-role filtering, scope selection, and authentication-source
selection. It deliberately rejects malformed security-context field types and
missing user identity. The new `access.rego` entrypoint combines base permission,
tenant, and API-key checks in one policy snapshot. The repository Rego suite and
isolated OPA integration tests cover its allow/deny outcomes. Credential
verification, production role-configuration loading, resource resolution, and
request wiring still remain.

The Helm policy bundle now matches the canonical `policies/` directory, including
the combined access rule, current role data, and provenance enforcement. The
ConfigMap includes runtime Rego files while excluding test modules. All server
deployment variants share an OPA sidecar definition and mount the entire policy
directory. A policy checksum triggers pod rollout on chart upgrades when policy
content changes. This also fixes the previously missing sidecar in the legacy
deployment during blue/green operation. Rust deployment tests detect source-copy
drift and validate rendered content and sidecars with OPA enabled and disabled.
The bundled policies pass all 60 Rego tests. No deployment has been performed;
the chart still starts the Python server pending Rust runtime parity.

Task dispatch now has a `PolicyAccess` adapter sequencing identity verification,
authoritative resource lookup, and the combined OPA decision. It rejects missing
or mismatched resource context; global scope is explicit. `RoleConfig::load`
loads the actual bounded policy data, retaining custom inherited role names and
validating defaults. Tests cover rejection before resource lookup, invalid
resource scope, custom roles, and combined access with an isolated OPA instance.
The tests' identity and resource adapters are synthetic. Production credential
verification, scope-consistent storage adapters, startup configuration, and HTTP
wiring remain incomplete; no auth or runtime cutover is claimed.

The native Keycloak session store now reads the legacy Redis record/index layout
and supports TTL-backed storage, expiry checks, token rotation, and local
revocation. Native mutations update token indexes atomically and stale indexes
cannot authenticate an old token. Six Python fixtures cover the public metadata
shape; Redis tests cover restart, expiry, collisions, and index type errors.
Tokens remain private to stored records and explicit accessors. OAuth verification,
provider logout/refresh, and login route integration are
still outstanding. No live sessions were read or modified during validation.

Conditional refresh storage now captures a single-use record snapshot before the
provider call and checks it atomically on completion. Tests exercise logout in
both commit orderings and eight competing refreshes, with one changed-record
commit succeeding. A replacement cannot switch user, tenant, realm, or session
ID. This covers local refresh/revocation coordination; the provider adapter still
needs token validation and handling for issued tokens whose local commit fails.
Separate logins must use distinct session IDs, and refresh must use the snapshot
API rather than the generic login store operation.

Keycloak issuer/audience helpers now have 45 captured Python reference cases.
The candidate claim policy restricts realm selection to the configured issuer
base and checks explicit integer expiry/not-before dates. Tests reject issuer
host substitution, path traversal, malformed audience types, and expiry-boundary
use. These are policy helpers only: JWT parsing, signature verification, key
transport/rotation, and an authenticated identity adapter remain incomplete.
The stricter realm-name and date-type acceptance rules are documented in the
Rust README and require deployment compatibility checks before cutover.

Bounded RS256 compact-JWT parsing and trusted-JWKS key selection are implemented.
The parser preserves exact signing bytes and rejects ambiguous encodings,
duplicate fields, unsupported algorithms/critical extensions, and token-supplied
key sources. Key selection validates unique IDs, RSA size, and signing purpose.
An independently OpenSSL-verified synthetic fixture covers a normal RS256 token;
negative tests cover algorithm and key-selection confusion. The resulting type
is explicitly unverified. Signature verification, trusted JWKS retrieval, and
construction of an authenticated identity remain outstanding.

The native HTTP transport now emits SSE with bounded subscriber queues, per-frame
write deadlines, heartbeats, final-event closure, and subscription cleanup.
Overflow terminates a subscriber instead of silently losing events while keeping
the connection open. Tests exercise real sockets and a Redis-backed task
cancellation delivered through the stream. Streams now use a separate bounded
worker pool, with permits limiting queued/running streams together. Excess stream
requests receive 503 without occupying normal request workers. A one-worker
socket test verifies normal health requests still work while the stream pool is
full. Replay/reconnection and authenticated
route integration remain incomplete. Existing Python streaming routes are not
removed or replaced yet.

Worker sequencing, bounded replay rings, per-worker state, and resume decisions
are now ported from the existing Python stream modules. Canonical cursor handling
matches 55 captured Python decisions. Tests replay a 50-event gap exactly and
cover epoch/window resync plus unsequenced advisories. Native bounds count UTF-8
bytes and reject noncanonical signed/coerced cursor numbers; these differences
are documented. Epoch minting uses Unix OS entropy. The worker-store lifetime
matches the Python process-local store; no durable replay guarantee is added.
Worker routes, non-Unix entropy, and the
documented real-worker disconnect/restart acceptance experiments remain pending.

The worker stream hub now performs replay snapshot and live registration under
one publication lock. Bounded replay prefixes are delivered before the live
queue, avoiding a replay/live gap without requiring the replay to fit in that
queue. Real-socket tests cover publication racing reconnect (events 51–150 in
order, once), resync before new live events, overflow followed by replay, and
cleanup after worker re-registration. This is a process-local delivery component;
authenticated worker routes and cross-process broker integration are unfinished.

Redis event transport is now implemented without third-party Rust crates:
dedicated acknowledged subscriptions, bounded frame decoding, legacy event
and task-update publication, and explicit disconnection. One Redis script
publishes each event to the global and type-specific channel. Tests against an
isolated Redis process verify both deliveries, Python-format input, malformed
input recovery, idle waits, authentication, and restart. Shared Redis task and
session regression suites also pass. Pub/sub remains non-durable and global
across Redis databases; this is not a tenant boundary or proof of publisher
identity. Missing envelope fields are rejected rather than defaulted. Worker
stream integration, agent registry, message publication, and proactive-rule
callbacks are still outstanding; the Python broker remains active.

The agent registry storage layer now supports registration, unregistration,
heartbeat, raw record lookup, and index candidates in Rust. It preserves legacy
card/hash data and publishes registration events, with type preflight before
writes. Role changes and unregistration remove outdated role memberships;
reserved names cannot overwrite index keys. Isolated Redis tests cover restart
persistence, events, role movement, retained extension fields, and failure before
partial index mutation. Full AgentCard validation, discovery age filtering,
race-safe stale cleanup, and authenticated route integration remain outstanding.
The Python registry remains in service until those contracts are implemented.

Discovery's storage-level heartbeat filtering and stale cleanup are now ported.
The strict age boundary, future-clock tolerance, nonpositive age-limit behavior,
and legacy inclusion of invalid/missing heartbeats are preserved. Cleanup now
compares the entire observed record, avoiding removal after a newer heartbeat or
registration. Tests exercise those interleavings, missing-hash registration,
index corruption, and calendar/microsecond boundaries. Full AgentCard validation,
enriched discovery responses, and authenticated endpoints are still incomplete;
the Python discovery API remains active.

AgentCard validation/serialization and enriched registry discovery are now
implemented. The model matches 355 captured Python cases across nested card
metadata and security schemes. Registry tests exercise typed registration,
lookup, response shape, role filtering, invalid cards, metadata fallbacks, and
optional stale cleanup. These replace the previously missing model and response
layers, but remain unconnected to public authenticated routes. Advertised
signatures and security schemes are metadata only; cryptographic verification
is still unresolved under the dependency boundary.

Inter-agent message publication and complete status-update payloads now use the
legacy broker contract in Rust. Message fields retain snake_case names and
nulls; status timestamps are preserved separately from publication time.
Sixty outputs captured from the Python methods are checked against both Redis
delivery channels. This completes those publication payloads, not the broker's
proactive-rule callbacks, recipient processing, or worker-stream integration.

Proactive-rule event filters and threshold predicates are now implemented in
Rust, matching 505 captured Python cases. Coverage includes numeric precision,
recursive equality, empty and malformed filters, and the legacy threshold DSL.
This is the decision-predicate layer only: PostgreSQL-backed rule selection,
cooldown/audit persistence, cron scheduling, tenant checks, and actual dispatch
remain incomplete. No active rule has switched from the Python engine.

Shared routing policy now has Rust complexity scoring, tier constraints, and
persistent-worker capability enrichment. Compatibility is checked against 322
captured Python cases, including Unicode lengths, nested metadata precedence,
conflicting guardrails, and existing capabilities. Threshold configuration is
explicit; startup environment loading is not connected yet. Model/selector and
personality resolution, final routing metadata, cron dispatch preparation, and
actual creation/notification still require porting before scheduled work can
switch runtimes.

Complete routing selection and metadata enrichment are now ported with explicit
configuration: request/metadata models, personality maps, automatic tier models,
worker targets, friendly selectors, and reasoning qualifiers. Tests compare 156
routing outputs and 38 normalization cases with Python. Startup environment
parsing, scheduled-dispatch input preparation, durable task creation, and worker
notification remain unimplemented in this path. Routing metadata is not trusted
authorization evidence. Existing Python execution remains active.

Scheduled-dispatch preparation is now implemented and tested against 155
captured Python bridge-call arguments and pre-creation errors. It connects job
metadata, input coercion, prompt/title defaults, and routing selection without
performing external writes. Tenant/user metadata is preserved for compatibility
and is not trusted authorization context. Durable creation, run reservation,
audit persistence, and worker notification are still required before this can
replace Python scheduled execution.

The routing environment loader now covers score thresholds, automatic model
selection, tier models, and personality maps. It is validated against 49 Python
configuration snapshots, with explicit native tests for redacted diagnostics,
duplicate JSON keys, and large thresholds. Decimal input parsing is shared with
scheduled dispatch. Candidate-server startup and authenticated dispatch still
need to consume this configuration; no production execution path has switched.

Worker notification eligibility and claim-capability normalization are now
ported, matching 194 Python reference cases. Unknown workspace ownership is an
explicit unresolved result, never an implicit allow. Busy state, targets,
workspace exceptions, and literal notification capability checks are preserved.
The runtime connected-worker registry, authoritative ownership resolution,
persona permission enrichment, durable claim enforcement, and stream-hub
integration still need implementation. Python worker delivery remains active.

The connected-worker registry now integrates routing eligibility with the native
SSE hub. It tracks local heartbeat, workspace and busy state; generation-bound
handles protect reconnects from stale callbacks. Reconnect retains replay,
and stream cleanup removes only the matching connection. Ownership callbacks
run outside locks and worker state is checked again before queuing a task.
Real-socket tests verify task/progress delivery and reconnect sequence continuity;
additional tests cover guard composition and lookup/busy-state races. This is
still local delivery: database heartbeat persistence, claim/release coordination,
persona scoping, cross-replica transport, and authenticated route integration are
not complete. No Python worker endpoint has been replaced.

Persona scoping is integrated into connected-worker notification through an
opaque `ScopedTask` value. Valid profile payloads match 64 Python cases, and
socket testing confirms restrictive lists replace conflicting task-supplied
scope data. Requested-profile lookup failures now stop preparation instead of
silently delivering an unscoped task. Lookup receives separate authenticated
tenant context, but its PostgreSQL implementation and tenant/shared visibility
rules are still pending. Worker-side enforcement and authenticated endpoint
integration remain unverified; Python production delivery has not changed.

Transient retry classification, attempt limits, capped backoff, error summaries,
and resumable-session selection are ported and match 220 Python reference cases.
The native component produces a plan without changing a task. Atomic durable
requeue, authoritative worker ownership checks, release-session persistence,
and terminal hooks are still required. No Python release endpoint has been
replaced, and the system-library/service boundary for PostgreSQL remains open.

Worker release request parsing and transcript-preserving release/retry planning
are implemented. Ninety-four Python reference cases plus native ownership,
task-binding, lookup-failure, and composition tests verify the preparation logic.
The plan retains the expected durable snapshot for conditional persistence;
no release is committed by this component. PostgreSQL transaction integration,
tenant authorization, revalidation of transcript state, claim release, and
terminal hooks remain outstanding. Python release endpoints are still active.

UTC-aware worker freshness and rule cooldown gates now match 84 captured Python
cases. Timestamp arithmetic normalizes offsets and treats naive database times
as UTC for these gates while preserving strict naive-only comparison elsewhere.
Boundary and registry/timestamp regressions pass. Authoritative worker lookup,
heartbeat persistence, and transactional cooldown reservation remain unfinished;
no background service has switched to the new helpers yet.

The distinct agent execution record is now ported: database conversion,
persistence/notification payloads, status timestamps, and cancellation semantics.
It retains durable worker ownership that Python's row hydration drops. Tests
cover 148 captured bridge cases, explicitly accounting for that correction,
and a scheduled-preparation-to-record path with workspace-existence checks.
No database writes occur in this layer. Authorization, transactional creation
and updates, and post-commit worker notification remain unfinished.

The native worker integration now binds registrations, scoped task payloads,
registry reads/removal, and notifications to explicit tenant context. Replay
state retains that binding across disconnects, preventing another tenant from
reusing a worker ID to access its history. Tests verify that forged payload
metadata cannot influence delivery and that cross-tenant targeting/removal is
rejected. This closes an integration gap before endpoint exposure. Verified
identity-to-tenant mapping, tenantless system-worker policy, and production route
integration remain unfinished; no live Python path was changed.

The complete Rust test suite passed after integration of tenant-bound worker
streams and execution records. A subsequent creation-path review separated
submission fields from database hydration: new records cannot inherit supplied
status, ownership, results, or execution timestamps. Creation also fills absent
model metadata as the Python bridge does. The four execution-record tests pass,
including a regression with injected stored-state fields. These factories still
perform no persistence and do not establish production endpoint parity.

Worker connection handles now retain a weak reference to their originating
registry. Heartbeats, assignment updates, workspace updates, and progress reject
handles from another registry even when worker IDs and generation counters
coincide. Registry clones continue to accept the same handle. Nine connected
worker tests pass, including socket-level checks for cross-registry progress
injection and a reconnect during an in-flight ownership lookup. This verifies
local lifecycle isolation; durable claims and authenticated routes remain pending.

Migration discovery and startup orchestration now have a standard-library Rust
implementation. Discovery reads bounded UTF-8 numbered SQL files in lexical
order, excludes administrative RLS scripts, and preserves the current runner's
standalone BEGIN/COMMIT wrapper-removal convention. A missing directory is an
error. The runner consumes a dedicated session, acquires the legacy advisory
lock before initialization, skips applied names, and stops on failed or uncertain
commits without retrying. Its adapter contract requires SQL and the tracking row
to commit together and the connection to close on drop. Four tests cover the
repository scripts and orchestration failure paths using a fake session. A real
PostgreSQL adapter, base-schema port, transaction integration tests, and startup
wiring remain required; no live database was touched and Python remains active.

The Rust migration module now embeds `rust-api/sql/base_schema.sql`, extracted
from all 69 base-initialization statements plus the migration tracking table.
The runner passes this SQL explicitly to its session adapter under the startup
lock. Legacy renames check source-column presence instead of hiding every SQL
error. Five tests pass, including statement order/fidelity against an offline
capture of the current Python initializer. PostgreSQL execution and upgrade
parity remain unverified; the local environment has a client but no initdb or
pg_ctl at the PostgreSQL 16 installation path. No live database was contacted.

Real PostgreSQL 16 integration now verifies the extracted base schema and the
current worktree's 38 numbered migration files in a disposable, network-isolated
Docker container. The test reruns base initialization, preserves seeded task
data through a legacy column rename, applies every migration transactionally,
and reruns base initialization after the upgrade. It passed. Some scripts write
their own tracking rows, so the adapter contract now explicitly requires the
legacy ON CONFLICT DO NOTHING behavior. The test uses psql solely as test
infrastructure; it does not implement or select the production database adapter.
Existing uncommitted SQL changes in the worktree were not included in this
scoped test commit. Deployment parity, broader upgrade fixtures, and the actual
Rust connection/transaction implementation remain outstanding.

Kubernetes CronJob resource generation now has a native implementation with no
third-party crates. It preserves legacy resource names (a private SHA-1 prefix
used only for naming), configuration defaults, trigger command/environment,
labels, suspension, timezone, history limits, deadline, and TTL. Tests pass for
29 offline Python resource cases and 16 naming cases, plus missing-token refusal.
No resources were applied. This migrates resource preparation, not the scheduler:
namespace lookup/authorization, cluster API reconciliation, authenticated trigger
execution, and the in-process cron/calendar path remain outstanding.

Cron runtime selection and tenant namespace resolution now match 160 captured
Python cases. Strict selection refuses disabled scheduling and unavailable
Knative execution; non-strict inspection retains the configured driver. Tenant
namespace lookups occur only in tenant mode with a nonempty tenant ID. Disallowed
cross-namespace overrides retain the default and expose a warning indicator;
lookup errors propagate. The resource builder also shares Python-compatible
whitespace trimming with runtime configuration. Both cron test suites pass.
Authenticated tenant lookup, initialized cluster transport, and integration into
running scheduler loops remain outstanding.

CronJob reconciliation sequencing is now implemented in Rust behind an explicit
cluster adapter: require an active/available Knative backend, check the namespace,
read and patch an existing resource, create on read/patch 404, and treat delete
404 as success. Other failures and uncertain mutation outcomes stop without
retries. Four tests cover successful sequences, disappearance during patch,
failure at each stage, inactive backends, and deletion outcomes. The reconciler
returns resource metadata, as Python does; it does not commit scheduler metadata.
Cluster authentication/transport, authorized namespace resolution wiring, and
scheduler database integration remain unfinished. No cluster requests occurred.

Conversation resume preparation is now native: original session routing metadata,
continuation defaults, Unicode-safe task titles, human-attributed message records
for database and cache, and optional local-agent prompt payloads. Eight offline
captures of the Python handler match the Rust outputs under deterministic routing,
IDs, and timestamps. Tests also pass the result through the execution-record
factory and verify the resumed session ID survives. No write, authorization, or
agent HTTP request is implied; session history retrieval, atomic persistence,
local initialization, and API route integration remain outstanding.

Workspace session-recovery access now has a Rust boundary matching the Python
endpoint's permission order: verified identity, initial sessions:write policy,
authoritative workspace lookup, exact nonempty tenant match, scoped policy, and
path validation. An administrator cannot bypass this endpoint's tenant match.
The path is returned only as a successfully authorized binding. Tests against
an isolated OPA instance with repository policies cover editor/viewer access,
API-key scopes, cross-tenant admins, missing ownership/workspaces, and invalid
paths; separate tests ensure identity failures and OPA outages never reach the
workspace lookup. All pass. Production verifier/storage adapters, session-to-
workspace ownership checks, and HTTP wiring remain outstanding.

Session recovery now has a second ownership boundary after workspace authorization.
The workspace binding retains its verified tenant privately and supplies it to
a scoped session resolver. The result must match the requested session ID and
workspace, plus any explicit session tenant. Legacy missing tenant values rely
on the recorded workspace association; missing workspace ownership never grants
access. OPA-backed tests cover matching and legacy sessions, foreign/missing
workspaces, conflicting/empty tenants, wrong IDs, missing rows, and storage
failure. Tests pass. This closes a native integration gap; the production
session resolver and history/resume endpoint wiring remain unfinished.

Verified session bindings now gate native history reads. The Redis reader uses
the legacy worker-message key and response shape, preserves expiry and contents,
and applies the requested limit. It rejects malformed envelopes and explicit
foreign session IDs at message/info/part levels. Database projection preserves
the existing UI shape while requiring each canonical row to retain the matching
session_id, preventing accidental relabeling of a mixed-session query result.
Integration tests run real isolated OPA and Redis together and pass for cache
misses, read-only behavior, limits, malformed/foreign data, and database response
projection. The actual database transport, memory/local-agent/local-file sources,
and full fallback orchestration remain unfinished; no live service was touched.

Native conversation cache append now uses a one-key Redis compare-and-set script
to prevent lost concurrent appends. It preserves existing worker association and
the legacy SET-without-expiry behavior, validates both existing and new message
session IDs, and refuses malformed/oversized history instead of overwriting it.
Only explicit conflicts retry (bounded to eight attempts); uncertain network
outcomes propagate. Real OPA/Redis integration tests pass, including eight
simultaneous appenders with every acknowledged message present exactly once,
unchanged data after rejected writes, and legacy worker/expiry behavior. This
updates only Redis; authoritative database writes, local cache coordination,
and wiring into the resume endpoint remain outstanding.

Conversation database codecs now normalize session and message rows, including
JSON-valued columns and timestamp output. Session records retain tenant ownership
internally and provide a checked resource projection for the access resolver;
public output retains the Python shape. Sixty-nine captured conversion cases
pass, and the real OPA/Redis history test now includes the message-row codec
before UI projection. This supplies conversion logic for the future database
adapter; it does not query PostgreSQL or replace active Python endpoints.

Standalone transcript presentation now has a Rust implementation preserving the
existing HTML/CSS layout, tool details, metadata labels, and empty-state text.
The renderer applies recursive credential redaction itself and HTML-escapes
content; user text cannot be interpreted as a template placeholder. Ten complete
Python HTML fixtures and all eleven credential-key cases pass. This ports
presentation only: signing, signature/expiry verification, task-scoped data
retrieval, response security headers, and endpoint integration remain required.
No signed transcript route has been enabled.

Integration checkpoint: the complete default Rust suite passed 161 tests, with
one opt-in PostgreSQL test ignored by design (previously run explicitly). Current
Clippy with all targets and warnings denied is clean after replacing fixed-size
chunk iterators in legacy resource-name hashing and simplifying a history check.
The affected cron resource and OPA/Redis integration tests passed again after
those changes. This is component-level evidence, not application parity: the
candidate server still lacks production identity/database adapters and the full
route/service wiring required to remove the Python runtime.

The local-agent resume transport is now native, using the existing bounded
loopback HTTP client and a verified session binding. Session IDs and workspace
paths are percent-encoded, initialization precedes any prompt, and the legacy
422 fallback removes the model for one retry. Successful non-JSON responses
remain null as in Python. Failed/uncertain requests do not launch a replacement
agent: this deliberately avoids the Python fallthrough that can duplicate work
after a failed message submission. Four real-socket tests pass for sequencing,
encoding, rejection, connection loss, absent prompts, response decoding, and
retry bounds. Workspace endpoint resolution, state updates, and API integration
remain unfinished; all test traffic stayed on ephemeral loopback listeners.

Local-agent history retrieval now uses the shared native HTTP client, which
supports bounded GET as well as POST without changing its no-redirect/no-retry
rules. The verified session ID and workspace directory are encoded into the
request, and returned message associations are validated before release.
Socket tests verify a single read-only request, encoded parameters, rejection of
malformed/mixed-session data, and error propagation. All six local-agent tests,
three HTTP transport tests, and two OPA integration tests pass; library Clippy is
clean. Full history fallback orchestration, endpoint selection from authoritative
workspace state, and API wiring remain outstanding.

Local-file conversation history now has a native read path for Linux x86-64 and
AArch64. It reads the existing session JSON layout through a verified binding,
rejects traversal IDs, opens each state component relative to held descriptors
without following symlinks, requires regular files, and bounds reads to one MiB.
Document/message session IDs must agree. Missing/empty history is distinct from
corrupt, inaccessible, or oversized state. Real filesystem tests pass for normal
reads, absence, corruption, foreign IDs, limits, traversal, and leaf/ancestor
symlinks; strict Clippy is clean. Other platforms explicitly return unsupported;
portable filesystem equivalents and full history fallback wiring remain pending.

Native history fallback now connects Redis, memory snapshots, local-agent HTTP,
local-file reads, and the database projection through one verified session
binding. Source precedence and the authoritative empty-agent behavior match the
legacy handler. Diagnostics retain redacted source failures; unlike Python's
silent empty fallback, a failed final database read returns an error. Integration
tests with actual OPA/Redis and an ephemeral HTTP agent verify cache precedence,
corrupt/foreign-source fallback, skipped database calls after hits, scoped
callback parameters, database failure, and empty-agent termination. They pass.
Production database callbacks, process cache lifecycle, and API route wiring
remain unfinished; the local-file branch retains its documented platform limits.

Permission integration now distinguishes read-only history bindings from writable
recovery bindings. A new sessions:read authorization entry point supports viewers
and read-scoped API keys without requiring write permission. The binding retains
its mutation capability privately; cache append and local-agent resume reject
read-only bindings before I/O. Actual OPA policy tests verify successful history
access and denied mutation for both identity types, alongside the existing
write-path cases. Tests and strict library Clippy pass. Production route and
identity/storage adapters remain required before exposing these paths.

The process-local conversation cache now has a native implementation keyed by
verified tenant, workspace, and session IDs. Mutation requires a writable
binding; snapshots support read-only history access. Limits cover session count,
aggregate serialized-message bytes, and per-document parsing bounds, with
incremental size accounting and no state change after rejected updates. Actual
OPA-backed tests pass for simultaneous appends, same session ID across different
workspaces, capacity recovery after removal, malformed/foreign data, and read-only
mutation denial. Strict library Clippy is clean. Coordinating this cache with
authoritative message commits and wiring worker-sync endpoints remain pending.

Durable message-write SQL now accompanies the Rust record path. Prepared values
come from a writable session binding; missing timestamps use the supplied clock,
while malformed timestamps are rejected. The parameterized upsert checks current
workspace/session tenancy, holds shared row locks against ownership changes,
and updates an existing message only within the same session. An isolated
PostgreSQL 16 test with all current worktree migrations applied passes for insert,
same-session update, foreign-ID collision, wrong tenant/workspace, legacy tenant
absence, and stale ownership. OPA-backed preparation tests and strict Clippy pass.
This verifies the statement through psql test infrastructure; the production
Rust PostgreSQL transport/transaction adapter is still not implemented.

The durable history read now has a parameterized SQL query and native result
codec. It rechecks and locks session/workspace ownership, distinguishes denied
access from empty authorized history, orders messages by creation time with an
ID tie-breaker, and applies a bound limit. The codec refuses missing authorization
results and foreign-session rows before UI projection. PostgreSQL tests with all
current migrations pass for normal reads, limits, absent/foreign sessions, empty
history, and ownership revocation. OPA-backed parameter/codec tests and strict
Clippy pass. The production PostgreSQL executor remains unfinished.

Session authorization now preserves separate read and write capabilities, since
OPA does not make `sessions:write` imply `sessions:read` for API keys. All history
sources and the combined reader reject write-only bindings before I/O. Tests
against the repository's OPA policies verify that these keys can still append
messages but cannot read cached, local, agent, or database history. The targeted
OPA and workspace-access suites, formatting check, and strict library Clippy pass.

Message persistence now has a consuming commit operation with immutable bound
parameters. It invokes publication only after the database adapter confirms a
commit with exactly the expected returned message ID. Tests cover unavailable
and uncertain outcomes, denied writes, invalid returned IDs/counts, and cache
publication failure after a successful commit. Unlike the Python resume path's
best-effort persistence followed by unconditional cache append, this operation
retains the distinction between durable success and cache repair. The production
PostgreSQL adapter is still required before this can replace the Python route.

The worker-sync content projection has been ported, with 17 fixtures captured
directly from the Python handler's nested extraction function. Tests cover its
content precedence, text-part joining, registry-payload suppression, malformed
shapes, and Unicode JSON fallback. The fixture test and strict library Clippy
pass. This is not yet a replacement sync endpoint: remaining work includes the
other normalized fields, persistence/cache coordination, and token billing.
Numeric fallback JSON currently preserves input token spelling rather than
Python's float formatting, so byte-for-byte parity is not yet established there.

Worker record projection now includes role/model fallback, worker-specific epoch
conversion, and cost/token/tool-call fields. Preparation connects these records to
the authorized message write plan and rejects foreign embedded session IDs.
Twenty-nine additional captured Python cases cover field precedence, explicit nulls,
model objects, boolean/numeric timestamps, and epoch boundaries. These tests,
OPA-backed preparation tests, and strict library Clippy pass. Worker identity and
ownership validation, sync endpoint wiring, and billing remain unfinished. Invalid
timestamp strings deliberately fail write preparation rather than acquiring a
misleading current timestamp; numeric JSON fallback formatting remains a parity gap.

Worker sync now has a separate authorization permit requiring verified worker
identity, matching request worker ID and tenant, and a current authoritative
workspace assignment. The permit prepares a worker-specific upsert that locks
and rechecks the worker, workspace, and session records before writing. This
prevents a stale permit from writing after workspace reassignment or worker tenant
changes. The verifier and assignment resolver remain adapter contracts; they are
not yet wired to production credentials or PostgreSQL. Existing generic message
writes remain available for user-initiated resume operations.

Worker sync batch preparation now validates every message and enforces count and
serialized-size limits before writing. Commit orchestration preserves ordering,
never retries, and stops on the first failure while reporting the confirmed
prefix length. Complete snapshot publication happens only after all writes
commit, including the legacy empty-snapshot case. This deliberately replaces the
Python handler's in-memory publication before best-effort persistence; it is not
a multi-message database transaction. OPA-backed tests exercise failures at each
position, uncertain outcomes, full success, publication failure, invalid trailing
messages, count limits, and empty batches. Endpoint and cache-adapter wiring remain.

A concrete Redis snapshot publisher is now available on the worker sync permit
for use after successful batch commit. It preserves the existing cache key and
worker ID/timestamp/messages envelope, including SET's removal of a previous TTL.
All session IDs and bounds are checked before mutation; empty snapshots are
supported. Integration checks use isolated Redis with OPA-authorized bindings to
verify replacement, worker attribution, TTL removal, rejected-input preservation,
and empty-history behavior. Full snapshots retain legacy last-writer semantics;
the endpoint, memory publication, and billing integration remain unfinished.

The worker sync permit now exposes one operation connecting batch validation,
confirmed database writes, and independent publication to memory and Redis.
Integration tests use real Redis and an OPA-authorized session with a controlled
database adapter. They verify successful dual publication, no cache mutation on
an unknown database outcome, independent cache failures, and clearing both caches
with an empty snapshot. Production authentication/database adapters and endpoint
and billing wiring remain incomplete; these tests do not establish route parity.

Token-count normalization and worker-message usage selection are now implemented
in Rust. Eleven Python-captured cases cover alias precedence, nested cache
counts, null/default handling, maximum integer counts, and the existing exclusion
of cache-write-only usage. Additional tests reject negative, malformed, and
out-of-range counts, and verify assistant/model eligibility and provider splitting.
The parser intentionally rejects values the permissive Python dataclass accepts
but cannot safely send as nonnegative PostgreSQL INTEGER usage. No balances are
charged and no Stripe reports are sent; durable idempotent recording is pending.

The Rust budget wrapper now calls the existing parameterized database function
through an adapter contract, preserves integer money values, validates result
types, and denies missing tenants. Query failures propagate as unavailable
instead of the Python wrapper's unconditional exception-path allowance. Unit
tests cover malformed rows, missing tenants, unavailable storage, request bounds,
and values beyond JavaScript's exact integer range. The isolated PostgreSQL
integration also decodes actual missing-tenant, prepaid-empty, and funded budget
decisions. Production execution and authorized route wiring remain pending.

Inspection found that the existing `record_token_usage` database function inserts
and charges every invocation without deduplicating message IDs. The new Rust
usage transaction protocol requires a tenant lock and ownership recheck, then a
fresh lookup under READ COMMITTED before deciding whether to charge. Identical
usage reuses the existing receipt; changed usage under the same message key is a
conflict, and multiple legacy matches must also be rejected for reconciliation.
Tests exercise new/replayed usage, conflicts, each failure stage, and uncertain
commit outcomes without retries. The production transaction adapter and rollout
across all charging paths remain unimplemented; Python's current charging path
does not yet participate in this protocol. This does not establish production
idempotency or a policy for incrementally updated token counts.

Usage recording now has concrete SQL for locking the tenant and checking stored
message/session/workspace ownership, followed by a separate existing-usage
lookup. The lookup returns at most two rows to detect legacy duplicate charges;
the Rust decoder validates IDs, monetary integer fields, counts, and limits.
Replay results preserve the charge ID/amount and report current tenant balance
and limit status because historical post-charge balances are not stored.
Isolated PostgreSQL checks cover valid/foreign ownership, missing usage, actual
recorded token counts, and duplicate detection. These statements do not replace
the still-required production transaction adapter or prove concurrent cutover.

The message-usage SQL adapter now implements transaction sequencing against a
dedicated connection interface: begin READ COMMITTED, bind and check ownership,
look up prior usage, optionally call the charge function, then commit. It rolls
back pre-commit failures and discards the connection on completion. Commit errors
are reported as uncertain without sending more SQL. Controlled-connection tests
check ordering, bound values, replay without charging, invalid inputs, and all
failure stages. The actual PostgreSQL connection implementation remains pending;
this adapter covers message-level usage, not user/task-level billing.

The combined worker sync operation now invokes an idempotent usage recorder only
after durable history succeeds. Tenant/session scope comes from the verified
permit rather than message metadata, and each input gets a distinct skipped,
recorded, or error result. Recording failures remain non-fatal to the completed
sync, while database failure prevents billing entirely. OPA-backed tests cover
forged tenant metadata, assistant/user selection, cache-read usage, invalid token
counts, continued processing after recorder failure, and failed-write suppression.
The actual recorder factory and HTTP endpoint remain unwired.

Worker sync now has bounded JSON body parsing and HTTP result formatting. Tests
cover required worker/message fields, object-only message arrays, payload limits,
the unchanged legacy success body, degradation count headers, and partial or
uncertain persistence errors. Authentication and body/permit worker matching
remain router obligations. No live route has been registered yet; the default
runtime remains unready pending production authentication and storage adapters.

The worker sync HTTP handler now connects parsing and response formatting to
the sync/cache/usage operation. Both workspace route names are supported, path
identifiers are decoded once, and URL scope plus body worker are checked against
the existing authorization permit. Tests cover malformed path components,
legacy aliases, wrong scope/worker/method/media type with no writes, and successful
dispatch with a controlled database. Production route registration remains
disabled until identity, ownership lookup, and database adapters are supplied.

The previously noted worker-content numeric spelling gap now uses the existing
Python-compatible number formatter, with JSON's Infinity spelling for overflow.
All 530 newly captured numeric cases pass, covering original input spellings,
negative zero, arbitrary-precision integers, exponent boundaries, subnormals,
overflow/underflow, and deterministic finite-float samples. Existing content and
record fixtures also pass, and strict library Clippy is clean. These are
serialization checks; production endpoint parity remains unestablished.

Canonical session metadata now has a Rust write-plan builder and scoped SQL
upsert. The plan derives workspace and tenant from a writable binding, rejects
conflicting payload scope, and serializes summary/timestamps. SQL locks and
checks workspace ownership and refuses an ID collision from another workspace
or tenant. Existing update-field semantics are retained, while a legacy null
tenant can be adopted within its verified workspace. OPA-backed preparation and
isolated PostgreSQL checks cover creation, updates, conflicting ownership, and
legacy adoption. Worker-list normalization, worker assignment authorization,
commit orchestration, and the session-list sync endpoint remain unfinished.

Worker authorization now supports a workspace-level permit so uploads can create
new sessions. Existing session-message authorization shares the same worker and
assignment checks. Session preparation normalizes the worker `created`/`updated`
aliases with the existing timestamp rules, then selects an upsert that rechecks
and locks current worker assignment and tenancy. OPA-backed tests cover a new
session and conflicting payload scope; PostgreSQL tests cover the assigned
worker, another worker, and stale assignment. Session-list batching, commits,
cache publication, and HTTP wiring remain unfinished.

Session-list sync now validates the complete bounded snapshot before persistence,
checks each committed session ID, and publishes the legacy Redis workspace
snapshot only after all writes commit. It stops without retry on partial or
uncertain persistence failure, reports the confirmed prefix, and retains the
old cache. Empty lists replace the cache without deleting durable sessions.
OPA/Redis integration checks cover invalid trailing sessions, partial writes,
successful publication, worker attribution, TTL clearing, and empty batches.
In-memory session-list caching, production storage, and HTTP wiring remain.

Durable session listing now has a parameterized Rust SQL contract and strict
result decoder. It checks workspace ownership, includes legacy null-tenant
sessions only through that workspace, orders by update time with a stable ID
tie-breaker, and applies the requested limit. The decoder distinguishes denied
access from an authorized empty list and rejects any row outside the bound
workspace/tenant. OPA tests cover permissions and result scope; PostgreSQL checks
cover legacy rows, limits, and foreign-tenant denial. Production execution and
the HTTP listing route remain unfinished.

Redis-backed session-list reads now require workspace read permission and check
each session's identifier and any explicit workspace/codebase/tenant fields.
They preserve snapshot timestamps without changing TTL, distinguish invalid
payloads from empty/missing snapshots, and reject cross-scope cache contents.
OPA/Redis integration checks cover a synced list, timestamp/TTL preservation,
foreign scope, corrupt JSON, and an empty snapshot. Source merging, pagination,
and the production listing route remain unfinished.

Session-list search and pagination now have a native implementation tested
against 75 cases captured from the Python endpoint's nested helpers. It preserves
the existing searched fields and summary tags, limit bounds, offset clamping,
stable descending order, and response envelope. Integer/float comparisons retain
large integer precision. Incompatible text/numeric sort keys return an explicit
error; structured sort keys are unsupported. Durable/cache merging and route
integration remain unfinished.

The source/durable session merge helper is now ported. Ten Python-captured cases
verify source-field precedence, shallow summary merging, duplicate handling,
empty-source behavior, durable-only sessions, and descending timestamp ordering.
The helper accepts already-authorized records and performs no I/O. It uses the
existing extended ISO date parser; broader Python `fromisoformat` syntax remains
outside this fixture coverage. The complete source-selection and HTTP listing
pipeline still need wiring.

The session-list selection pipeline now connects Redis, a supplied memory
snapshot, optional agent/local reader adapters, durable row decoding, merge,
and pagination. All source rows are scope-checked; explicit database denial
is returned even with cache data. Source/storage outages are retained as
degradation diagnostics, and no-source/database-failure does not become an empty
success. OPA/Redis tests cover durable enrichment, cached degradation, database
denial, corrupt Redis with memory fallback, and the legacy empty-agent stop.
Agent/local reader implementations, production database execution, and HTTP
listing route wiring remain pending.

The concrete running-agent session-list reader is now connected to the listing
pipeline's reader interface. It encodes the authorized workspace directory,
requires read permission, accepts only bounded arrays with valid session IDs,
and rejects explicit foreign scope. Socket tests cover GET/path encoding,
empty results, malformed responses, and non-success status responses. The
endpoint registry and production listing route remain unwired.

The local-file session-list reader now implements the same reader interface.
It preserves legacy summary fields, filename ID defaults, title defaults, and
message counts, while omitting message bodies. Malformed JSON files are skipped;
explicit foreign scope fails the source before public projection. Reads use a
held Linux directory descriptor with no-follow opens, bounded file counts and
aggregate bytes. Tests cover legacy summaries, skipped files, scope-validation
ordering, symlinks, and aggregate limits, alongside existing history tests.
Sorting and pagination remain in the shared listing pipeline. Python's live
`_read_local_sessions` stays until the production route switches to Rust.

The Rust session-list HTTP handler now invokes the source-selection, merge,
search, and pagination pipeline with an authorized workspace binding. It checks
route scope before any source access and maps invalid queries, methods, denied
storage access, and unavailable sources to explicit HTTP failures. Unit tests
cover path decoding and query parsing; the real OPA test fixture exercises the
handler's successful filtered response, degraded database fallback, denied
storage, and rejected requests without database calls. This is an HTTP adapter,
not yet a production route cutover: verified identity resolution and the live
PostgreSQL transport remain outstanding. Python's live session-list handler is
therefore still required. Integer query parameters currently use signed 64-bit
validation rather than Python's arbitrary-precision integer range.

Worker session-list synchronization now has a Rust HTTP adapter connected to
`session_sync::run`. Route scope and payload worker identity must match the
verified assignment permit before storage access. It validates JSON media types,
request size, and array shape; the persistence pipeline validates every session
before the first write. The OPA/Redis integration fixture covers successful
publication, wrong workspace/worker/tenant rejection, invalid trailing sessions,
and an uncertain second commit that preserves the old Redis snapshot. Failure
responses expose confirmed session count and unknown outcome without implying
rollback or retry. This deliberately replaces Python's best-effort success
semantics at cutover; the live Python route remains until production adapters
are connected. Process-memory session snapshots are connected in the following increment.

The session-list pipeline now reads a concrete, bounded process-memory cache
rather than an unscoped caller-provided slice. Worker session sync publishes
validated snapshots to memory after confirmed persistence and reports memory
and Redis outcomes separately. Tests exercise memory publication, preservation
on uncertain commits, clearing on empty sync, capacity rejection without losing
the prior entry, foreign-scope rejection, and continued Redis publication when
memory is full. This completes the in-process cache branch; it does not resolve
the pending production identity and database transport boundary.

History fallback now uses the concrete `MemoryHistory` cache, removing the
caller-provided slice that could omit tenant/workspace selection. Its integration
tests exercise shared session IDs in distinct workspaces, read-only access to
writer-populated history, rejection of foreign session messages before insertion,
and durable fallback after removal. At commit `648a11b6`, the complete default
Rust suite passed 200 tests, with two PostgreSQL integration tests excluded by
their explicit ignored-test gate. This is a component validation checkpoint,
not evidence of production cutover or a completed Python migration.

The session-history HTTP adapter now invokes the Rust history pipeline with a
verified session binding. Exact route matching and workspace/session checks run
before any source lookup; GET responses preserve existing source-dependent
history envelopes. Limits are explicitly bounded to 0–4,096 with a default of
100, replacing Python's negative/unbounded slice behavior. Storage failure is a
redacted 503 rather than a successful empty response with an exception string.
Tests cover routes, limits, memory-backed success, mismatch rejection, ordinary
empty storage, and unavailable storage. The live Python history endpoint remains
required until production identity, ownership resolution, and storage wiring are
complete.

The running-agent and legacy-file session-details readers now preserve session
metadata while enforcing the authorized session boundary. Agent socket tests
cover encoded GET requests, malformed or mismatched responses, embedded foreign
messages, and non-success status codes. Local-file tests cover legacy omitted
IDs and custom fields as well as mismatched IDs/messages. The authorization
fixture verifies that write-only session bindings cannot invoke either reader.
Local history shares the scoped file-details read, so explicit foreign scope
cannot bypass validation through the history path. These are source adapters;
the details fallback coordinator and HTTP cutover remain to be completed.

Session-details source selection is now connected in Rust: agent, local file,
then durable storage. The new scoped SQL filters by verified workspace, tenant,
and session, while allowing legacy null session tenant fields only inside the
verified workspace. The decoder rechecks scope and the exact session ID, rejects
multiple rows, and preserves the canonical public database record. Integration
tests cover the SQL against isolated PostgreSQL, including existing, legacy,
missing, foreign-workspace, and denied-tenant cases; OPA fixtures exercise the
verified-binding parameters and missing/denied/unavailable decode outcomes.
This completes the read coordinator, not the live production route cutover.

Session details now have an HTTP handler connected to the source coordinator.
The handler checks both route IDs against the verified binding, accepts GET,
and preserves successful session objects. Tests cover exact/encoded route
matching, response parity with the coordinator, missing records, denied reads,
unavailable or malformed storage, and rejection before database access.
The adapter deliberately distinguishes missing data from service failure;
Python's live route remains until production authentication and persistence
connections can be wired and tested end to end.

The local resume operation now connects routing/preparation, scoped message
persistence, independent memory/Redis publication, and the local agent exchange.
It preserves the successful legacy init/resume response shapes while stopping
before agent invocation on an uncertain database commit. The OPA integration
fixture uses a real loopback agent server to assert commit-before-request
ordering, checks that failed persistence leaves the cache untouched, and covers
an agent failure after a confirmed prompt commit with a failed cache update.
Unlike Python's best-effort prompt write, durable failure cannot be reported as
successful resume. This operation still requires active-session state updates,
monitoring, generated IDs, remote/on-demand paths, and HTTP/runtime wiring.

Native UUID v4 generation now removes externally supplied IDs from the normal
local-resume call. The Unix implementation reads OS entropy with the standard
library, preserves 122 random bits, and applies the UUID version/variant bits.
Failure to read entropy stops before persistence or agent calls. The adapter
returns an explicit unsupported error on non-Unix platforms. Local resume
uses the existing Python `msg_` and `prt_` compact-ID formats after validating
the session scope; the explicit-ID entry point remains for deterministic tests.
Remote resume and the production HTTP/runtime wiring remain outstanding.

Local resume now includes a durable active-session update after agent success.
The SQL locks the eligible session and conditionally updates only its verified
workspace/tenant. Isolated PostgreSQL tests cover valid and legacy sessions and
show that foreign or missing sessions and wrong tenants leave the previous
active session intact. The resume fixture checks that prompt-write failure and
agent failure do not trigger activation. Activation failure has its own error
variant, preserving the distinction between an agent failure and a later state
commit failure. Production connection wiring is still required.

The local resume HTTP branch is now connected to native ID generation, prompt
persistence, cache publication, agent init/message calls, and active-session
commit. Unit tests cover exact routes and body validation. The OPA fixture now
runs the successful socket exchange through this HTTP handler, checks rejected
requests leave storage untouched, and verifies an uncertain activation commit
returns `agent_completed: true` and `outcome_unknown: true`. This is still the
local branch only: production branch selection, remote task submission,
on-demand agent startup, and runtime identity/database connections remain.

Remote resume now has a creation-only execution-task persistence operation.
It uses the existing AgentTask codec and checks prepared resume scope before
producing SQL parameters. The SQL admits only a session in the verified
workspace/tenant with a same-tenant assigned worker, inserts pending state, and
does nothing on task ID conflict. It cannot overwrite another task through an
upsert. PostgreSQL tests cover valid/legacy sessions, collisions, foreign scope,
and missing worker assignment. OPA fixtures cover no publication on failed or
ambiguous commit and preservation of successful creation when publication fails.
The remote resume coordinator and actual notification wiring remain unfinished.

The remote-resume coordinator now connects preparation, native IDs, shared
prompt persistence, durable task creation, and publication after commit. Local
resume uses the same extracted prompt/cache implementation. Tests exercise
prompt failure preventing task creation, task failure preventing publication,
retention of the task ID on uncertain commit, publication failure after a
successful task write, and prompt-free resume. Existing local socket tests and
Python-derived resume preparation fixtures continue to validate shared behavior.
These are ordered separate commits, not an atomic prompt-plus-task transaction;
failures report the confirmed prefix. Worker notification and runtime routing
remain to be connected.

Remote resume now has a concrete connected-worker publication path. It validates
pending task state and resume scope, applies trusted persona profile scoping,
and delegates tenant-aware targeting and live SSE publication to the existing
worker registry. The integration fixture commits a resume task, checks that the
profile lookup occurs afterward, and reads actual SSE output to verify task ID
and persona restrictions reach the eligible worker while a worker in another
tenant and a worker missing the required runtime capability get no task event. Queued delivery is not a claim or execution acknowledgement. Real
profile/ownership resolvers and authenticated runtime connections remain open.

The remote-resume HTTP adapter is now connected, with shared local/remote request
validation. The integration fixture drives remote task creation and scoped SSE
through HTTP, verifies invalid requests do not touch storage, and checks that
notification failure preserves the successful durable queue result with an
error-count header. A unit test verifies uncertain task commits retain the task
ID and confirmed prompt state. Local resume's socket tests continue to exercise
the extracted common validator. Authoritative branch selection and production
runtime wiring are still required before the Python route can be retired.

Resume-target selection now has scoped SQL and a validated Rust decoder. The
query binds session, workspace, and tenant, and returns the assigned worker's
tenant alongside the local port. Selection preserves remote/local/startup
precedence while rejecting foreign worker tenants and paths changed since
workspace authorization. OPA fixtures cover precedence, invalid ports, changed
paths, and missing records; isolated PostgreSQL tests cover real target fields,
legacy sessions, and denied scope. Production dispatch through this selector and
the on-demand startup branch remain unfinished.

## Protocol consolidation correction

The later [agent protocol boundary](rust-agent-protocol-boundary.md) supersedes
plans above to expand direct local session creation and prompting. The existing
Rust worker already consumes resume metadata and owns session execution. The
unused creation/prompt helpers have been removed; next integration work should
connect the existing task/worker protocol and verify real session continuity.
Existing local compatibility branches remain until their callers are cut over.

## Clean cutover authorization (2026-11-22)

The user confirmed there are no users requiring compatibility and authorized a
complete lift-and-shift. This supersedes earlier plans for a long-lived legacy
protocol path: target current A2A and MCP directly, update UI/worker callers, and
remove obsolete Python and old wire models as those replacements land. Preserve
stored data and verify authentication, authorization and execution rather than
adding compatibility adapters. Initial A2A 1.0 message/part codecs are now in
`protocol::v1`; endpoint and task lifecycle integration remains unfinished.

### Native timezone transition reader

The std-only cron module now reads bounded system TZif files following
[RFC 9636](https://www.rfc-editor.org/rfc/rfc9636.html). It selects the 64-bit
block in versions 2–4, validates transition ordering and indexes, preserves
second-resolution offsets, and recognizes unspecified local-time records.
System zone names cannot escape the administrator-controlled zoneinfo tree.
Leap-aware files are explicitly unsupported rather than interpreted as Unix
timestamps.

Tests cover version 1–4 fixtures, post-2038 transitions, exact transition
boundaries, truncated/malformed input, and the installed New York spring
transition. POSIX footer recurrence and named-zone occurrence selection are now implemented
in Rust. The parser supports fixed offsets, explicit daylight rules, Julian and
ordinal dates, month/week/weekday rules, and signed transition-hour extensions
from TZif versions 3–4. Daylight rules without explicit dates are rejected rather
than resolved using an implicit platform default. Recurring daylight calculations
use the application's supported UTC years 1–9999.

The cron evaluator resolves local candidates back to UTC, skips nonexistent
wall times, and considers both occurrences of repeated times. Tests cover future
New York transitions, southern-hemisphere seasons, Ireland's negative daylight
offset, Lord Howe's half-hour change, Samoa's skipped day, leap-day semantics,
cross-year transitions, all-year daylight time, invalid syntax, and agreement
between direct UTC and named UTC evaluation. The 17 cron/timezone tests and
strict all-target Clippy pass.

This replaces the earlier timezone-reader limitation. Rule updates and durable
cron creation, updates, dispatch, and the owned cron worker now use these
methods. The API entry point and development command still require work before
the Python services can be retired.

### Rule CRUD verification checkpoint

After rule creation and cron worker integration, the full regular Rust check
completed with 311 passed, zero failed, and 12 PostgreSQL tests ignored by that
mode. Dependency checks and strict all-target Clippy passed. The isolated
PostgreSQL conversation/runtime test was also run explicitly and passed,
covering rule CRUD, scheduling, authorization, and transaction failures.
This is not a claim that all 12 isolated PostgreSQL tests were rerun or that
the standalone executable has replaced the Python runtime.

### Full PostgreSQL and executable checkpoint (2026-11-23)

After persona assignment, the current worktree passed all 12 isolated PostgreSQL
tests: five schema tests and seven wire/runtime tests. This includes copied
binary migration startup, migration rollback, execution and billing transaction
behavior, and the expanded shared-runtime HTTP/scheduler/persona tests. The
dependency guard passed. Output was captured in
`/tmp/rust-persona-full-postgres.log` for this session.

The compiled executable's help and live probe behavior were checked separately:
`/health/live` returned 200, `/health/ready` and `/v1/a2a` returned 503, and
`/v1/agent/worker-profiles` returned 404. Those observations confirm the shared
runtime has not been activated in the executable. The Rust README now describes
that distinction and current run/check commands instead of retaining stale
incremental implementation notes. The system-service/tool boundary for
production TLS and credential verification is still awaiting clarification.

### Agent-definition reads (2026-11-23)

The shared Rust runtime now serves GET collection, worker collection, and
individual agent-definition routes. Reads require verified tenant identity and
OPA agent:read permission. Database definitions must belong to the tenant, as
must their worker when assigned. The global collection includes the six builtin
definitions by default and excludes hidden/native database definitions; worker
collections include native definitions but exclude hidden ones. Individual
reads can retrieve hidden definitions owned by the tenant.

Collections support bounded limit/offset pagination and reject unknown or
duplicate filters. SQL guards reject oversized rows or pages before JSON
decoding. Builtin IDs can also be read directly. This increment does not provide
definition mutations or activate these routes in the standalone executable;
the Python handlers remain until cutover.

Validation: strict all-target Clippy passed, and the isolated PostgreSQL
conversation/runtime integration test passed with new coverage for tenant and
worker isolation, builtins, hidden/native filtering, pagination, malformed
filters, and individual/aggregate response limits.

### Agent-definition writes (2026-11-23)

The shared runtime now accepts POST on a worker's agent collection and PUT or
DELETE on its individual definitions. These routes require OPA agent:write,
lock the tenant-owned worker, and lock an existing custom definition before
editing or deleting it. Native definitions and definitions belonging to another
worker or tenant cannot be changed. The server assigns identity and ownership;
clients cannot set them.

Writes validate a bounded JSON body, preserve omitted fields, allow explicit
null for optional fields, and return 409 for duplicate worker/name pairs.
Create/update return the stored definition inside the success/agent envelope.
A failed or uncertain commit returns 503 with the definition ID. Oversized
stored responses roll back edits rather than returning success without a
readable result. The standalone executable and Python cutover remain pending.

Validation passed: strict all-target Clippy and the isolated PostgreSQL
conversation/runtime integration test, including duplicate-name conflicts,
cross-tenant/native protection, optional-field clearing, oversized response
rollback, and deferred commit failure for all three write methods.

### Durable workspace detail reads (2026-11-23)

The shared Rust runtime now serves GET /v1/agent/workspaces/{id}, with the same
verified identity and OPA codebases:read checks as workspace listing. The
database query enforces tenant ownership and refuses inconsistent assignments
to another tenant's worker. The response includes persisted Git URL/branch,
agent configuration, synchronization state, and workspace metadata; a SQL
size guard rejects oversized records before JSON decoding.

Unknown or duplicate query fields are rejected. The optional
include_runtime_status flag preserves ordinary non-VM reads. A VM workspace
with a VM name returns 503 when live status is requested, since the native VM
provisioner integration is still missing. Reading its stored metadata remains
available without the flag. This route has not replaced the Python endpoint
in executable startup, and live VM status remains an explicit parity gap.

Validation passed: strict all-target Clippy and the isolated PostgreSQL
conversation/runtime integration test. New cases cover persisted Git fields,
encoded IDs, tenant and worker ownership, query validation, non-VM and VM
status requests, method checks, and oversized metadata.

### Local PostgreSQL TCP startup (2026-11-23)

The native PostgreSQL session now shares its framing, protocol negotiation,
query binding, bounds, and connection-error handling across Unix sockets and
loopback TCP. TCP uses a literal address, a nonzero port, and a bounded connect
timeout; it performs no DNS resolution or automatic reconnection. It continues
to refuse password/SASL authentication requests without sending credentials.
This follows the same PostgreSQL wire protocol used over Unix sockets:
https://www.postgresql.org/docs/18/protocol.html

The executable accepts --postgres-address as an alternative to
--postgres-socket for migration startup. Both or neither are rejected, and
non-loopback addresses are rejected before migration. This permits a local
trust-configured database but does not solve password-protected development
database access. The shared application runtime still takes a Unix-socket
configuration; production credential verification and TLS remain pending.

Validation passed: strict all-target Clippy, four regular wire tests, and all
13 isolated PostgreSQL tests (five schema and eight wire/runtime tests).
The new TCP integration covers bound queries, rollback, close-on-error,
executable migration startup, and idempotent repeat startup against a real
disposable PostgreSQL server published only on loopback. Six invalid CLI
configurations were also checked directly. Full PostgreSQL output is recorded
in /tmp/pg-tcp-full-postgres.log for this session.

### Shared-runtime PostgreSQL transport selection (2026-11-23)

The shared connection configuration now carries an explicit Unix or TCP
endpoint. HTTP handlers, worker streams, execution transactions, billing,
conversation reads, rule and loop dispatch, maintenance and health workers,
and local-agent reservations use that choice when opening a session.
Connection creation remains bounded and does not add automatic retries.
Background worker configuration validation accepts only absolute Unix paths
or nonzero loopback TCP addresses.

The runtime integration fixture can now run against either transport. Its TCP
variant exercises the same real database/policy-backed request, task, worker,
conversation, billing, loop, health, rule, persona, and definition behaviors as
the Unix variant. Fixture setup and independent database assertions may still
use the private Unix socket. This change supersedes the previous note that
application runtime configuration was Unix-only.

This does not provide password authentication, remote TLS transport, or
production user/workload credential verification. The executable's HTTP
listener remains probe-only, and make dev has not cut over.

Validation passed: the complete regular check (312 passed, no failures,
14 PostgreSQL tests skipped by that mode), strict all-target Clippy, and all
14 isolated PostgreSQL tests (five schema plus nine wire/runtime tests).
Both Unix and TCP shared-runtime variants passed. Session logs are
/tmp/runtime-tcp-full-check.log and /tmp/runtime-tcp-full-postgres.log.

### Worker-confirmed workspace registration (2026-11-23)

POST /v1/agent/workspaces now supports the worker-confirmed registration path
in the shared Rust runtime. It requires a verified worker identity and an
existing worker row in that tenant. A submitted worker_id must match that
identity. Ownership and initial status come from the server, not request
fields; remote paths are recorded without accessing the API host filesystem.

Registration and addition to the worker's advertised workspace list commit
atomically. Repeating an explicit workspace_id can update metadata only when
tenant, worker, and path match the existing binding. The handler refuses
reassignment of another worker's workspace or relocation of existing
session/task data. Optional Git metadata is preserved when omitted on repeat
registration. Unknown fields, inline Git tokens, and VM provisioning requests
are rejected. An uncertain commit returns the workspace ID for reconciliation.

This implements worker confirmation only. UI-originated validation scheduling,
Git clone dispatch/credential storage, and VM provisioning remain migration
gaps. The executable still has not activated the shared application runtime.

Validation passed: strict all-target Clippy and the isolated PostgreSQL
conversation/runtime test, including verified-worker mismatch, tenant
conflicts, path immutability, repeat registration without duplicate
advertisements, metadata updates, and rollback of both workspace creation and
worker advertisement on deferred commit failure.

### UI workspace validation requests (2026-11-23)

POST /v1/agent/workspaces without a worker_id now requires a verified user,
OPA codebases:write and tasks:write, and workspace write authorization. It
selects a recently active worker in the caller's tenant, reserves a workspace
with pending_registration status, and inserts a register_workspace task in
the same transaction. The task carries the requested path/configuration and
the selected target_worker_id. It uses the existing task protocol and worker
pending-task discovery, with notification attempted only after confirmed
commit. Publication failure does not undo persisted work.

Normal workspace authorization excludes pending_registration rows, so users
cannot submit ordinary workspace tasks before validation. Worker confirmation
at the same endpoint requires the assigned worker identity and original path,
then activates the workspace. Explicit workspace IDs are creation-only for
UI requests; conflicts do not reassign existing workspaces or create duplicate
validation tasks. Uncertain commits return both workspace and task IDs.

This replaces the legacy unowned __pending__ registration marker with an
owned pending workspace and scoped task. Git clone/credential handling and VM
provisioning remain separate gaps; this path accepts container/path
registration requests only. The executable still does not serve these routes.

Validation passed: strict all-target Clippy and the isolated PostgreSQL
conversation/runtime integration test. New cases exercise pending task
discovery, refusal of premature user tasks, worker activation, duplicate-ID
conflicts, no available worker, and rollback of both records on commit
failure. End-to-end execution by the separate worker binary remained unverified at
this checkpoint. The later worker-catalog audit below corrects the initial
source-location check.

### Worker catalog contract audit (2026-11-23)

Correction: the agent repository is present in this checkout. Its source moved
under codetether-agent/crates; checking only codetether-agent/src was
insufficient. This audit reads the current agent worktree without changing or
building it.

The agent's codetether-a2a-http workspace/catalog/request.rs and
workspace/sync.rs both request GET /v1/agent/workspaces. The Rust server now
serves its authenticated, tenant-scoped catalog at that path as well as
/v1/agent/workspaces/list. Both use the same handler and response, including
the persisted git_url and git_branch needed by workspace consumers. POST at
the same path continues to dispatch registration requests. The catalog
response remains an array accepted by the agent's workspace_entries parser.

The agent's workspace/register.rs confirms cloned workspaces through POST
at that same path. However, no dedicated register_workspace handler was found
in the current Rust agent crates. codetether-a2a-worker-core's
task_driver/special/run.rs handles clone_repo and forage explicitly; other
task types go to ordinary execution. Therefore the server-side queued path
validation flow is not yet proven executable by this worker. Worker-side
validation and confirmation remain required, along with broader claim,
release, and stream contract verification before cutover.

Validation passed: strict all-target Clippy and the isolated PostgreSQL
conversation/runtime integration test. Added coverage confirms both catalog
URLs return identical responses, retain Git metadata, require authentication,
exclude foreign-tenant records, and coexist with POST registration.

### Worker stream request compatibility (2026-11-23)

The agent's codetether-a2a-stream/src/worker_request.rs sends agent_name and
worker_id query parameters plus X-Worker-ID and X-Agent-Name headers to the
worker SSE endpoint. The native endpoint previously rejected every query.
It now accepts these as optional consistency assertions: worker identity must
match the credential verifier, and agent name must match the persisted
registration. Query/header disagreement or identity mismatch is rejected;
duplicates, unknown query fields, malformed encoding, empty values, and
oversized/control-containing values are rejected before subscription.

X-Codebases and X-Workspaces remain non-authoritative advertisements. They
cannot change the worker's tenant or grant workspace access. Subscription
expiry, revocation checks, and database-owned delivery remain unchanged.
This closes a request-shape gap only; it is not proof of full compatibility
with every current worker task discovery, claim, or completion message.

Validation passed: all three worker-event unit tests, strict all-target
Clippy, and the isolated PostgreSQL conversation/runtime integration test.
The live SSE test now uses the agent's query/header shape, advertises foreign
workspace paths, and still receives only authorized task delivery. Wrong
worker/name assertions and duplicate parameters are rejected.

### Named worker pending-task polling (2026-11-23)

The current agent's codetether-a2a-http/src/worker/pending.rs requests
/v1/agent/tasks?status=pending&agent_name=NAME. The shared runtime now directs
that named request shape to the worker-scoped pending queue. It requires a
verified worker credential and checks the asserted name against the active
database registration under the same read transaction. The name does not
select a different worker. Discovery keeps the canonical queue's tenant,
workspace-owner, capability, target-worker, retry-time, and active-run filters.

The response is the existing tasks/has_more envelope, which the inspected
client accepts. Only status=pending and one nonempty agent_name are accepted
on this path; additional scope or pagination selectors are rejected.
User task-list requests without agent_name retain their existing behavior.
The canonical worker queue remains /v1/worker/tasks/pending. An agent polling
without its name is therefore not covered by this adapter, and full worker
claim/completion interoperability remains unverified.

Validation passed: strict all-target Clippy and the isolated PostgreSQL
conversation/runtime integration test. The named agent poll and canonical
worker queue return identical envelopes; anonymous requests, mismatched
names, duplicate fields, wrong status, and caller-selected worker scope are
rejected. Existing user-listing tests continue to pass.

### Worker claim request and receipt (2026-11-23)

The current agent's codetether-a2a-http worker/claim/request.rs posts a task_id
body to /v1/worker/tasks/claim. The native API now recognizes that endpoint
alongside /v1/agent/tasks/{id}/claim and sends both through the same verified
worker, routing, ownership, lease, and transaction logic. The body endpoint
requires a bounded nonempty task ID. On the task-specific endpoint, an
optional body task_id must agree with the path. X-Worker-ID, when supplied,
must agree with the credential verifier; duplicate headers are rejected.

The codetether-a2a-worker-core claim/record.rs decoder requires worker_id as
well as task_id. Native HTTP claim receipts now include worker_id from the
verified identity in addition to the persisted run/lease receipt. Optional
provider credentials and attempt identity are not invented. This change does
not add verification of the agent's optional proof-signing headers; the
runtime still requires its caller to supply a real credential verifier.

Validation passed: strict all-target Clippy and the isolated PostgreSQL
conversation/runtime integration test. The agent URL successfully claims
and reclaims its task with the required receipt fields; malformed/missing
task IDs, conflicting path IDs, foreign-tenant tasks, mismatched worker
headers/body fields, unexpected query parameters, and anonymous requests
are rejected. Existing renewal and completion tests still pass.

## Shared application HTTP host (2026-11-23)

`Runtime::serve` now owns the shared application dispatcher and serves buffered
API responses and worker SSE streams through the bounded HTTP server. It reads
the server clock for each request, rejects non-loopback cleartext listeners,
and drains HTTP and SSE handlers on shutdown before dropping runtime services.
`Runtime::respond` supplies the same dispatcher for deterministic integration
tests. Unmatched requests use the executable's existing probe/404 handling;
readiness remains 503 rather than claiming that missing services are available.

Listener tests cover probes, unknown routes, authentication failures on ordinary
and streaming APIs, public-listener rejection, and runtime disposal on shutdown.
The PostgreSQL runtime integration test now exercises this shared dispatcher
instead of maintaining separate SSE routing in its test harness.

The binary still requires production credential-provider wiring before it can
construct this host. This change does not switch `make dev`, authenticate an
unsigned identity, remove Python endpoints, or establish complete API cutover.

Validation: application host listener tests 2 passed; the real PostgreSQL
conversation/runtime integration test passed (21.75 seconds); strict all-target
Clippy passed with warnings denied. Scoped whitespace checks passed.

## Native PostgreSQL SCRAM authentication (2026-11-23)

The native wire client now supports explicit SCRAM-SHA-256 password connections
on Unix sockets and literal loopback TCP addresses. Startup validates the server
nonce, bounds the iteration count (4096–1,000,000), derives the client proof,
verifies the server signature, and requires AuthenticationOk only after that
verification. Nonces use 24 bytes from OS entropy. The connection deadline also
bounds password derivation. Password methods reject trust fallback, cleartext
password authentication, MD5, and channel-binding-only offers.

This follows PostgreSQL's existing [SASL authentication protocol](https://www.postgresql.org/docs/current/sasl-authentication.html)
and [RFC 7677](https://www.rfc-editor.org/rfc/rfc7677.txt); no new protocol is
needed. SHA-256, HMAC, PBKDF2 and canonical Base64 are implemented in Rust with
no external crates or subprocesses. The password subset is deliberately
explicit: printable ASCII, 1–1024 bytes. Unicode SASLprep, remote database TLS,
and SCRAM-SHA-256-PLUS remain unimplemented. This is not an independent
cryptographic audit or a claim of full PostgreSQL authentication coverage.

The executable accepts `--postgres-password-env NAME` for startup migrations,
reading only that named environment variable. Passwords are not command-line
arguments or diagnostic text. Missing credentials and failed authentication
exit unsuccessfully. Existing callers without a password retain peer/trust
behavior and still refuse password challenges. Shared application connection
configuration still needs the new credential option propagated before the
application can use password-protected databases.

Validation covers published digest/HMAC and RFC 7677 exchange vectors,
malformed challenges, nonce/iteration limits, invalid server signatures,
timeouts, authentication downgrade rejection, and actual PostgreSQL over both
local transports. The database test also verifies wrong-password rejection,
missing environment credentials, executable schema migration and idempotent
migration reruns.

Results: SCRAM unit tests 4 passed; regular wire tests 5 passed (10 integration
tests intentionally excluded from that run); SCRAM/PostgreSQL/migration test
passed; existing trust/TCP/migration regression passed; strict all-target
Clippy and scoped whitespace checks passed.

## Shared SCRAM connection configuration (2026-11-23)

`postgres::usage::Config` now carries an optional validated `Password`, so all
runtime code using `Config::connect` can require SCRAM over either supported
local transport. The credential has no Debug or Display implementation; clones
share its backing storage without fetching ambient environment variables.
Omitting it preserves explicit peer/trust connections. Invalid passwords are
rejected during construction; a wrong or missing password never triggers an
automatic fallback from SCRAM to trust.

Worker event streams now clone the entire connection configuration, retaining
credentials for their subsequent ownership and revocation checks. Executable
startup constructs this same configuration and passes it to the migration
adapter, removing separate password-specific migration constructors.

A new runtime regression requires SCRAM on every TCP connection while retaining
Unix trust only for fixture setup and legacy low-level test helpers. It runs
the existing tenant-isolation, task lifecycle, session, worker stream, workspace,
profile, rule, health, and background-service assertions through that shared
configuration. Separate tests exercise credential-preserving clones on Unix and
TCP, wrong/missing credentials, and executable migrations.

This supersedes the preceding entry's limitation about runtime credential
configuration. It does not resolve API credential verification, remote TLS,
Unicode SASLprep, or the remaining Python application cutover.

Validation: the SCRAM-backed runtime regression passed in 105.29 seconds;
credential-cloning and executable-migration integration passed in 4.54 seconds.
`./rust-api/check.sh check` passed the dependency guard, strict all-target
Clippy, and 321 regular tests (16 integration tests excluded from that run).
Scoped whitespace checks passed.

## Existing database environment configuration (2026-11-23)

The executable now reads the first nonempty `DATABASE_URL` or
`A2A_DATABASE_URL` when no explicit `--postgres-*` settings are present.
This preserves the Python application's precedence. An invalid selected URL
fails without trying the other variable, and explicit options must remain a
complete configuration rather than mixing credentials from different sources.
The executable does not source `.env` files; its caller exports the environment.

`Config::from_url` parses the supported subset of the existing
[PostgreSQL connection URI format](https://www.postgresql.org/docs/current/libpq-connect.html#LIBPQ-CONNSTRING-URIS)
without another Rust dependency: postgres/postgresql schemes, explicit user and
database, optional SCRAM password, loopback IPv4, bracketed loopback IPv6,
localhost mapped to IPv4 loopback, and percent-encoded absolute Unix socket
directories. Port defaults to 5432. Percent escapes are decoded once; plus
characters remain literal. Encoded database names may contain Unicode.

Only the query option `sslmode=disable` is supported. Requested TLS modes,
unknown or duplicate query options, remote hosts, DNS names, multi-host lists,
fragments, malformed escapes, empty credentials, and control characters are
rejected before connecting. URL/password text is not included in errors.
The same shared configuration supplies migrations and application connections.

This closes the environment-configuration gap for supported local databases;
remote TLS, Unicode password normalization, API identity verification, and the
full application cutover remain open.

Validation: three URL parser tests and three executable configuration tests
passed. Real SCRAM/PostgreSQL integration passed with URL-driven migrations
over TCP and Unix sockets, empty-primary fallback, explicit-option precedence,
and idempotent reruns (4.58 seconds). Strict all-target Clippy and scoped
whitespace checks passed.

## Native RS256 signature verification (2026-11-23)

`UnverifiedToken::verify_signature` now verifies RSASSA-PKCS1-v1_5/SHA-256
against an explicitly supplied, validated issuer-trusted RSA public key. It
uses the exact original compact-JWS signing input, rejects signature integers
outside the modulus, and compares the complete encoded message including
padding, DER SHA-256 DigestInfo, and digest. It does not scan for a matching
hash suffix or accept shortened padding/trailing bytes. Existing parser and
key-selection restrictions still reject algorithm confusion, embedded keys,
duplicate key IDs, weak keys, and malformed encodings.

The implementation follows [RFC 8017](https://www.rfc-editor.org/rfc/rfc8017.txt)
and the [RS256 definition in RFC 7518](https://www.rfc-editor.org/rfc/rfc7518.txt).
Public modular arithmetic uses bounded standard-library vectors. It is only
for public-key verification, not private RSA operations. SHA-256 is shared
with the SCRAM implementation; no Rust dependency or runtime subprocess was
added. Accepted key bounds remain 2048–8192 bits with bounded public exponents.

Independent OpenSSL/Node fixtures cover valid 2048-, 4096-, and 8192-bit keys,
public exponents 3 and 65537, invalid padding/type/DER/hash/trailing bytes,
signatures equal to the modulus, and changed payloads. Arithmetic is also
checked against wide-integer reference calculations across carry boundaries.
Private fixture keys were not retained. These checks do not constitute an
independent cryptographic audit.

This supplies signature verification, not a complete authenticated request
pipeline. Trusted issuer-bound key retrieval, claims policy, identity mapping,
and runtime integration must still be completed; parsing or a valid signature
alone must never authorize a user or worker.

Validation: five JWT tests passed, including independent signature vectors
(8.02 seconds). `./rust-api/check.sh check` passed the dependency guard,
strict all-target Clippy, and 329 regular tests (16 integration tests excluded).
The real PostgreSQL SCRAM/migration regression passed with the shared hash
implementation (7.12 seconds). Scoped whitespace checks passed.

## Issuer-bound Keycloak access-token verification (2026-11-23)

`TrustedIssuer` now combines native RS256 verification with exact issuer
binding, the existing audience/authorized-party policy, expiration/not-before
checks, required subject, and Keycloak bearer access-token purpose. It rejects
ID, refresh, DPoP and confirmation-bound tokens on this bearer-only path.
A token signed by the same key for another issuer still fails the issuer check.
Only this verification path can construct `VerifiedAccessToken`; its
application-specific claims still require schema validation and tenant
resolution before authorization.

A trusted JWKS snapshot can be supplied explicitly or loaded from a bounded
absolute local file. The configuration binds that snapshot to one issuer and
an explicit validity deadline. Expired snapshots fail closed, and loading a
missing or invalid replacement does not silently fall back to another file.
The caller owns the provenance and filesystem access controls of the trusted
file. This primitive performs no token-directed key fetching or automatic
network refresh.

Signed fixtures test issuer separation, audience/azp behavior, expiry and
not-before boundaries, wrong key with the same key ID, wrong token purposes,
confirmation claims, missing/empty subjects, duplicate key IDs, file bounds,
and snapshot expiry. Live Keycloak login, automatic trusted-key refresh,
HTTP authentication and database tenant mapping remain unfinished.

Validation: all 11 tests across JWT signatures, Keycloak claims policy, and
combined verification passed. Strict all-target Clippy and scoped whitespace
checks passed. The new tests use independent synthetic signatures and do not
contact a live identity provider.

## Keycloak HTTP authentication and tenant resolution (2026-11-23)

The shared runtime now accepts `KeycloakAuthentication` as its actual HTTP
credential verifier. It extracts one unambiguous Authorization Bearer value,
verifies the issuer-bound access token against the server clock, validates role,
scope and user-profile field types, and resolves tenant ID by the signed realm
in PostgreSQL on every request. No request header/body or token-supplied tenant
ID, authentication-source override, root role array, API-key scope, or SPIFFE
claim can replace that context.

The adapter returns a private, request-scoped user identity and never returns
worker identity from a user token. Both worker claims and worker streams deny
such users. Unknown tenants retain a verified user with no tenant, allowing
`/v1/tenants/me` to return its existing 404. Lookup failure yields 503 rather
than substituting a caller-selected tenant. Invalid credentials and malformed
identity fields fail before database access; expired key snapshots yield
unavailable rather than bypassing verification.

The real HTTP/PG integration uses independently signed tokens with the actual
server clock, not a synthetic authenticator. It verifies tenant reads, spoofed
identity rejection, worker-operation denial, fresh tenant mapping after a
realm change, and database-failure handling. The default binary still needs
application construction and provider configuration; trusted-key refresh and
SPIFFE/SPIRE verification remain separate unfinished work.

Validation: the real signed-token HTTP/PostgreSQL integration passed in 4.06
seconds, including worker-stream denial. The bearer-header ambiguity unit test,
strict all-target Clippy, and scoped whitespace checks passed. These tests use
synthetic issuer keys; no live Keycloak login is claimed.

## Executable application startup (2026-11-23)

Normal startup now constructs and hosts the shared application runtime after
validating Keycloak/policy configuration and applying database migrations.
It uses the real Keycloak authenticator, the shared database configuration,
OPA client and loaded role definitions, MCP discovery, and bounded worker
registry. `--probe-only` remains the explicit database-free diagnostic mode;
`--migrate-only` remains independent of API authentication configuration.

Required API configuration is `KEYCLOAK_ISSUER`, `KEYCLOAK_REALM`,
`KEYCLOAK_AUDIENCE`, `CODETETHER_JWKS_FILE`, `CODETETHER_JWKS_VALID_UNTIL`, and
`CODETETHER_POLICY_DATA_FILE`. `OPA_ADDR` defaults to loopback port 8181.
Missing configuration or expired key snapshots fail before schema mutation.
OPA decisions are requested by protected handlers and fail closed if unavailable.

This is not the full application cutover. Workload identity and automatic
background-service startup are still missing. No extra lifecycle callbacks are
registered; committed-task worker notifications remain in the owned handlers.
The application readiness response stays 503 with
`application_cutover_incomplete`, instead of incorrectly reporting that its
now-connected identity and persistence implementations are absent. Root
`make dev` and deployment packaging still require migration and verification.

The signed-token integration now launches the actual executable as well as
the shared host, checks authenticated/anonymous tenant access and worker-stream
denial, and retains database error and tenant reassignment checks. The separate
startup regression still verifies migration-before-listener ordering and failure
before listening.

Validation: both isolated PostgreSQL integration tests passed (signed-token
application startup and migration ordering/failure), along with two application
host tests, four startup configuration tests, strict all-target Clippy, and scoped
whitespace checks. Identity tests use synthetic signed tokens; live Keycloak
browser login and the full application cutover remain unverified.

## Executable cron startup and live service credentials (2026-11-23)

The Rust executable can now own cron pollers for explicitly configured workspaces
using `CODETETHER_CRON_WORKSPACES` and `CODETETHER_SERVICE_TOKEN_FILE`. The file
contains a signed Keycloak access token, not an unsigned service identity.
The shared Keycloak verifier handles both API requests and background credentials.
Each background authorization rereads the bounded regular file, verifies the
signature and current expiry, and fetches the current database tenant mapping.
Subject, realm, and tenant are pinned to the initial verified identity, while
roles and scopes are refreshed. Atomic token rotation for that same identity is
supported. There is no cached permanent admin grant.

Startup fails before opening the listener if configured credentials or workspace
authorization fail. Earlier pollers are dropped/joined if a later workspace fails
startup; previously committed work is not rolled back. Each started poller runs
one page of at most 100 rules every 30 seconds and independently rechecks OPA and
workspace ownership. Authorization/dependency failures halt the poller and emit
a diagnostic without credential data. Restoring a credential after a halt
requires restarting the API. Automatic token acquisition, other background
service startup, SPIFFE/SPIRE, and full application cutover remain unfinished.

Validation: the isolated PostgreSQL/OPA executable integration verifies real
signed service-token startup, committed scheduled work, token rotation, role
refresh, rejected principal/tenant changes, missing/oversized token files, expiry
halting, and denied-permission startup. It passed alongside the existing signed
HTTP authentication and migration-ordering regressions, seven startup/host unit
and integration tests, strict all-target Clippy, and scoped whitespace checks.
Tokens and issuer keys in these tests are synthetic; no live Keycloak browser
login or production scheduler deployment is claimed.

## Executable health/rule startup (2026-11-23)

`CODETETHER_HEALTH_WORKSPACES` now enables the existing tenant-scoped task-queue
and task-metric health pipeline from normal Rust executable startup. It uses
`CODETETHER_SERVICE_TOKEN_FILE`, with the same live signature/time verification,
principal/tenant pinning, and OPA authorization as cron. Up to 16 explicit
workspaces are permitted; the poller uses a 30-second interval, 100-check limit,
100-rule page size, and 100-page budget. Retained pages are drained before a new
sweep. Cron and health may be enabled independently or together.

Health events now have an actual executable-owned Redis publisher, configured
with local `CODETETHER_REDIS_ADDR` and optional `REDIS_USERNAME`/`REDIS_PASSWORD`.
The connection is checked before either scheduler starts. Publication happens
after commit; runtime Redis failure logs the failed publication count without
pretending the committed health result was rolled back. Identity/authorization
failures and interrupted rule processing now emit halt diagnostics. Redis pub/sub
remains live, non-durable notification, and pending rule continuations are still
in memory. HTTP/database probes and other background-service startup remain
unfinished; this does not constitute the full application cutover.

Validation: all four executable PostgreSQL integration tests passed, including
cron, TCP migrations, migration ordering, and the new Redis-authenticated health
startup test. The latter verifies persisted degraded health, a corresponding
published Redis event, the resulting rule task, expiry halting, denied-permission
startup, and failure before listening when Redis is unavailable. Seven scoped
startup/host tests, strict all-target Clippy, and whitespace checks also passed.

## Live-authorized tenant recovery at startup (2026-11-23)

Normal Rust startup now accepts `CODETETHER_RECOVERY_ENABLED=true` alongside
`CODETETHER_SERVICE_TOKEN_FILE`. It derives the tenant from verified identity and
the database, then runs the existing recovery pipeline every 30 seconds with a
100-row bound per operation: daily loop resets, orphan-iteration recovery,
completion reconciliation, and overdue execution expiry. It can run independently
of cron and health monitoring.

`Runtime::start_tenant_maintenance` now owns an `Arc` to a live identity verifier
instead of checking a borrowed identity only at startup. Before each bounded
sweep it verifies identity and OPA automation/task permissions again and requires
the same tenant. Failure sets `halted_authorization`, emits a redacted diagnostic,
and stops before that sweep mutates data. The executable uses the rotatable
Keycloak service identity; low-level `Worker::start` remains an explicitly trusted
internal constructor, while `start_authorized` provides the guarded path.
Restart is required after an authorization halt. This change does not implement
remaining workload identity, loop dispatch startup, extra execution callbacks,
HTTP/database health probes, or the final Python removal.

Validation: five executable PostgreSQL integration tests passed. Recovery startup
expired an overdue task, recovered an orphan iteration, and reset daily counters;
after credential expiry it halted and left a newly overdue task untouched. The
broader SCRAM-authenticated runtime regression also passed (89.88 seconds),
including the updated maintenance API. Seven startup/host tests, strict all-target
Clippy, and scoped whitespace checks passed.

## Executable loop dispatch with live authorization (2026-11-23)

`CODETETHER_LOOP_WORKSPACES` now starts perpetual-loop dispatch from the Rust
executable, using the shared verified service token file. Each of at most 64
explicit workspaces gets a 15-second poller, a 100-loop page limit, and the existing
0.8 model downgrade threshold. The existing transactional due-time, daily-limit,
budget, iteration/task creation, and scoped worker-notification behavior remains.

`Runtime::start_loop_worker` now owns the identity verifier and rechecks automation,
task, and workspace permissions before each page. It pins the original tenant
and workspace path, and halts with observable status and a diagnostic if live
authorization fails or the binding changes. The low-level trusted constructor
remains available, while `start_authorized` adds the guard for application use.
Committed task dispatch still independently checks durable ownership. Expired
service credentials require correction and an explicit restart after a halt.

This wires another existing Rust service into the executable; workload identity,
remaining integrations/probes, deployment and development entry points, and final
Python removal are still unfinished.

Validation: all six executable integration tests passed. The new loop test
created an iteration and task, expired its service credential, and verified that
a newly due loop remained undispatched. The broader SCRAM-authenticated runtime
regression passed in 99.95 seconds, covering the updated loop API and existing
scoped worker delivery. Seven startup/host tests, strict all-target Clippy, and
scoped whitespace checks passed as well.

## Stop recovery after uncertain commits (2026-11-23)

Recovery previously halted only when the execution-expiry batch itself returned
an uncertain commit. A daily-reset or orphan-recovery commit failure could still
be followed by more writes, and loop-feedback reconciliation discarded the
uncertainty while continuing through its page.

The worker now stops at the first uncertain daily reset, orphan recovery,
completion reconciliation, execution expiry, or timeout-feedback commit and
records `uncertain_phase` with `halted_unknown_commit`. Reconciliation reports
uncertainty and stops before later candidates. Timeout feedback stops before
later feedback transactions, but preserves the confirmed task-expiry count and
publication of already committed tasks. Known successful earlier phases remain
counted; no rollback of those phases is implied. Operators must reconcile durable
state before restarting a halted worker.

Validation: an isolated PostgreSQL fault-injection test passed for all five
phases, checking halt status, preserved earlier commits, untouched later work,
and completion-page short-circuiting. The broader SCRAM-authenticated runtime
regression passed in 85.30 seconds, including normal recovery and the updated
post-commit feedback assertions. Strict all-target Clippy and scoped whitespace
checks also passed.

## Native SPIFFE JWT-SVID verification foundation (2026-11-23)

Reviewed the current upstream [JWT-SVID specification](https://github.com/spiffe/spiffe/blob/main/standards/JWT-SVID.md)
and [SPIFFE ID specification](https://github.com/spiffe/spiffe/blob/main/standards/SPIFFE-ID.md).
The new verifier uses that existing protocol. Its separate JOSE profile allows
only `alg`, optional `kid`, and optional `typ` (`JWT` or `JOSE`). Bundle selection
requires `use=jwt-svid`; ordinary OIDC signing keys are not substituted.

The URI parser canonicalizes scheme/domain case while preserving path case,
rejects ambiguous paths, userinfo, ports, escaping, query/fragment components,
and enforces the domain/URI size limits. `TrustedBundle` binds trusted key
material to a configured domain and audience, with snapshot expiry and optional
issuer enforcement. Missing key IDs search only the bounded trusted key set.
Signature verification uses the existing native RSA implementation, followed by
required audience/expiration and optional not-before/issued-at checks.

The initial algorithm support is RS256 only. There is no claim of complete
algorithm support, live SPIRE interoperability, bundle discovery/refresh,
transport security, tenant/role authorization, or executable worker-auth wiring.
The Python SPIFFE path remains until those replacements are implemented and
verified. Synthetic signed fixtures exercise accepted tokens and rejected
headers, signatures, claims, domains, keys and identity strings.

Validation: all 13 SPIFFE, JWT, and Keycloak policy/verification tests passed,
including independently generated RSA signatures and existing padding-rejection
cases. Strict all-target Clippy and scoped whitespace checks passed. No live
SPIRE service or worker authentication route was exercised in this change.

## Executable SPIFFE authentication and durable worker authority (2026-11-23)

The executable now composes Keycloak user authentication with an optional RS256
SPIFFE provider. Explicit configuration supplies a bounded local bundle file,
its deadline, trust domain, audience, and optional issuer. Credential parsing
selects a verifier only; a selected workload credential must pass SPIFFE
verification and is never retried as a user credential after rejection.

The provider resolves `agent_identity_bindings` on every request, checks that its
tenant still has the stored Keycloak realm, and builds OPA context from stored
roles and provenance. It does not trust tenant/role/worker claims or path
segments. Worker authority additionally requires a unique active registration
whose `spiffe_id` and tenant match the binding. Missing, inactive, foreign, or
ambiguous registrations cannot supply a worker identity. Database failure does
not become an anonymous or legacy-token fallback.

Verified worker stream identity carries the earlier of signed token expiry and
bundle expiry. Existing stream registration checks apply, but open streams do
not continuously re-resolve the authority binding; new requests do. This does
not complete live SPIRE integration: additional algorithms, refreshing bundles,
transport security, identity provisioning, and remaining worker-protocol coverage
still require implementation. Existing Python auth is retained until that work
is verified.

Validation: seven executable PostgreSQL integration tests and the separate
Keycloak HTTP regression passed. The SPIFFE test exercises a real signed-token
claim through the executable, rejects foreign tasks and forged worker IDs,
checks inactive and ambiguous registrations, ignores forged token authority,
bounds stream identity expiry, and fails closed on stale tenant mapping and
unavailable bindings. Seventeen scoped identity/startup/host tests, strict
all-target Clippy, and whitespace checks passed. Issuer keys are synthetic;
no live SPIRE deployment or browser login is claimed.

## Reload mounted SPIFFE bundles for each authentication (2026-11-23)

Executable SPIFFE authentication now uses `BundleFile`, which validates the
operator-provisioned file at startup and reloads a bounded regular-file snapshot
for every authentication. Atomic file replacement adds/removes trusted keys
without restarting the process. Missing, corrupt, oversized, or unusable files
fail closed; previously accepted keys are never retained as a fallback.

Domain, audience, optional issuer, and `SPIFFE_BUNDLE_VALID_UNTIL` remain pinned
to startup configuration. Updating keys cannot extend that deadline. Existing
streams still have their original verified deadline and are not retroactively
reauthenticated by this change. The source of mounted bundle updates remains an
external trusted operator/service; automatic SPIRE acquisition is unfinished.

Validation: three SPIFFE tests passed, including replacement by a different
signing key, old-key rejection, recovery, size/missing/corrupt-file handling, and
fixed-deadline enforcement. The executable PostgreSQL test verifies key removal
returns 401, broken/missing bundles return 503, and restoring the bundle succeeds
without restart. The Keycloak HTTP regression, six startup/host tests, strict
all-target Clippy, and scoped whitespace checks also passed.

### GitHub webhook envelope migration

`rust-api/src/github/webhook.rs` now validates the GitHub App webhook envelope
without third-party crates. It verifies HMAC-SHA256 over the original body before
UTF-8/JSON parsing, rejects duplicate signature/event headers and security fields
in trailers, and bounds payload and secret sizes. Tests include GitHub's published
signature vector, Unicode bodies, tampering, ambiguous headers, malformed JSON,
and size limits. The digest covers the body only: changing unsigned delivery/event
headers cannot create a different deduplication key. The event header is a hint,
not an authenticated authorization claim.

Protocol reference: [GitHub webhook validation](https://docs.github.com/en/webhooks/using-webhooks/validating-webhook-deliveries).
The native HTTP route supports durable intake as configured below. Installation
token acquisition, task dispatch, and result comments remain migration work.
Envelope validation alone is not delivery acceptance.

GitHub mention normalization is also available in `github::mention` and
`github::payload`. It covers the five existing mention event families, bot alias
boundaries, explicit fix/assignment/retry language, self-authored event exclusion,
new mentions on edits, review-change requests, and inline review context. A parsed
context is not permission to execute: the caller still needs configured installation
and repository ownership checks and durable task admission. The native HTTP route
uses these modules; the remaining Python execution integration still uses its
Python mention helpers.

GitHub mention intake now has a native transactional inbox (migration 104,
`postgres::github_inbox`). Operator-provided installation/repository bindings are
checked against the signed context, and the target workspace must belong to the
configured tenant. The runtime wrapper revalidates the service identity and
workspace write grant before commit. Receipts retain immutable routing and parsed
context; exact replay is a no-op, while changed routing on replay is a conflict.
Authorization failure rolls the transaction back, and uncertain commits are
reported as such. Inbox consumption into execution remains unfinished.

### Configure native GitHub webhook intake

`POST /v1/webhooks/github` now supports durable mention intake. Set
`CODETETHER_GITHUB_WEBHOOK_FILE` to an operator-owned JSON configuration:

```json
{
  "app_slug": "codetether",
  "signing_secret_file": "/run/secrets/github-webhook",
  "service_token_file": "/run/secrets/github-intake-service",
  "repositories": [{
    "installation_id": 12345,
    "tenant_id": "your-tenant",
    "repository": "owner/repo",
    "workspace_id": "your-workspace",
    "worker": "your-worker",
    "model": "provider:model"
  }]
}
```

The service token is a CodeTether identity with write access to the configured
workspace, not a GitHub installation token. Secret and token files are reloaded
for each request. Paths must be absolute; unknown fields, invalid installation
IDs, and ambiguous repository bindings are rejected. Missing configuration
returns 503. Valid signed pings and non-actionable events return an explicit
non-accepted response. Actionable mentions require exact installation/repository
matches and fresh service/workspace authorization before durable acknowledgement.
A replay returns `duplicate: true`; a changed pinned routing configuration returns
409. Successful intake means queued only: inbox consumption, GitHub installation
tokens, execution, and result publication still need implementation. Do not switch
a working GitHub automation over expecting full task execution yet.

Review decisions are preserved in the normalized `fix_requested` field. A
submitted `changes_requested` review is actionable even if its existing bot
mention has no fix verb; approved/commented reviews still require explicit fix
intent. Dismissed reviews are ignored. The original review body is retained when
it already mentions the bot. This matches the Python dispatch decision and avoids
losing review intent between webhook parsing and later inbox consumption.

`github::checkout` now validates GitHub API snapshots into issue/PR checkout
plans. PR plans require an open, unmerged PR whose base and head repositories both
match the configured repository; fork heads are rejected. Issue plans verify the
default-branch ref and commit and retain the deterministic `codetether/issue-N`
work branch. Both validate object numbers, commit hashes, and branch syntax, and
construct the clone URL from the configured repository rather than using an
untrusted `clone_url`. Callers must fetch snapshots from the authenticated,
configured GitHub destination. Network fetching, duplicate-open-PR checks, and task
admission remain unfinished; these plans do not themselves create work.

`github::client` fetches checkout snapshots through a fixed loopback gateway with
an explicitly supplied installation bearer token. The gateway must verify TLS
and pin its upstream to GitHub; no destination is taken from webhook data. Reads
send `Accept: application/vnd.github+json`, `User-Agent: CodeTether`, and
`X-GitHub-Api-Version: 2026-03-10`. This is the newest version listed in
[GitHub's supported versions](https://docs.github.com/en/rest/about-the-rest-api/api-versions)
at implementation time; the [breaking changes](https://docs.github.com/en/rest/about-the-rest-api/breaking-changes)
were reviewed for the repository, issue, ref, and PR reads used here.

Authorization is rechecked before each read and after assembling the validated
checkout. Transport failures, redirects, and non-200 responses fail without
following destinations or retrying. Response sizes inherit the bounded local HTTP
transport. Branch names are encoded as path components. Installation token
acquisition, configured background consumption, duplicate-open-PR lookup, and task
admission are still required before this executes GitHub work end to end.

Issue checkout preparation now queries open PRs for the exact
`owner:codetether/issue-N` head with `per_page=1`. This is an existence query, not a
complete-list query: one valid match is enough to return `OpenPullRequest(number)`
instead of preparing more work. Returned repository, head branch, state, and PR
number are validated; malformed responses and authorization revocation fail the
lookup. The query's head parameter is encoded. A later admission transaction must
still serialize local tasks, and remote state must be checked again before PR
creation; this read alone cannot prevent concurrent external PR creation.

`github::installation_token::exchange` exchanges an explicitly supplied signed
app JWT for a repository-scoped installation token through the fixed loopback
GitHub gateway. It sends the pinned REST version, requires 201, rechecks service
authorization after the response, and validates expiry against a post-request
clock sample. Tokens within 30 seconds of expiry are unusable; lifetimes over
one hour plus clock allowance are rejected. The credential type has no Debug or
serialization implementation and accepts the newer long installation-token
format. Tokens must not be stored in task metadata.

Protocol reference: [GitHub installation access tokens](https://docs.github.com/en/rest/apps/apps#create-an-installation-access-token-for-an-app).
App-JWT signing, trusted credential loading, refresh integration, and background
inbox consumption remain unfinished. This exchange function alone does not make
the GitHub workflow operational.

`github::app_jwt` prepares RS256 compact-JWS signing bytes with the configured
app/client ID, an issued-at value 60 seconds in the past, and a nine-minute
expiry. Finalization verifies a supplied signature against an explicitly trusted
RSA public key before producing a bearer credential. Expired/nearly expired
credentials are not returned. It does not implement private RSA arithmetic or
select a signing backend. The no-third-party-library constraint's allowance for
system crypto services/tools remains a requested clarification; JWT construction
and public-key verification do not depend on that decision.

`github::task_plan` builds clone and follow-up build metadata from an actionable
mention, validated checkout, and explicit routing configuration. Both stages keep
the workspace, worker, model, GitHub installation, repository, and commit context.
PR plans target the existing branch and carry inline review context; issue plans
use their deterministic branch and provenance metadata. Plans retain the existing
100 priority and seven-day execution timeout. They contain no bearer credentials.
Issue and PR prompts retain the API title and description snapshots, including
Unicode and line breaks. Empty/null descriptions are accepted; missing titles,
NUL characters, and oversized text fail validation instead of being truncated.

The plan builder does not persist work; the transactional admission primitive
is described below. GitHub clone-completion handling is still missing. The existing post-clone handler still excludes
`source=github-app` until that workflow is wired and tested.

Native GitHub task admission is implemented in `postgres::github_admission`,
with migration 105 linking an inbox receipt to its clone task and execution run.
The transaction locks the tenant before checking active repository/issue work,
locks the inbox receipt, validates its configured routing and workspace tenant,
rebuilds the plan from stored mention context, and applies cleanup/budget gates.
Task creation, queued run creation, and inbox consumption commit together. A
replay returns the original task/run after checking their tenant and workspace;
changed routing or another active task returns a conflict. Authorization runs
before admission and before commit. No external calls or worker notifications
occur inside this transaction.

The admission callback must enforce service identity, task-create permission,
and workspace-write permission. The runtime wrapper `admit_github_task` now pins the authenticated service
subject and rechecks automation, task-write, and workspace-write permissions
through OPA before admission and commit. It compares the authorized workspace
path with the locked database snapshot. The background inbox consumer and
GitHub post-clone completion are still not connected; this does not complete
the GitHub execution cutover.

`pending_github_tasks` now exposes bounded discovery for configured GitHub
workers. Batches contain at most 100 event digests and issue/PR routing hints,
ordered by receipt time and digest. Reads leave inbox rows untouched; consumed
or admitted events are excluded. Tenant, installation, and repository filters
are mandatory, and changed workspace/worker/model bindings fail explicitly.
The runtime uses the same pinned service identity and OPA workspace checks as
admission, including a recheck before returning results. Discovery is advisory:
competing consumers must still use the atomic admission transaction.

`process_github_task` now connects one pending event to remote checkout reads and
atomic task admission. It pins the service subject, rechecks workspace access and
installation-token expiry before each HTTP read, and performs no remote calls
inside a database transaction. Successful admission consumes the receipt; the
next step returns idle when the queue is empty. Non-fix mentions return an explicit
guidance outcome, and an existing issue PR returns its number; both remain pending
until their user-facing notices are handled. Snapshot conflicts and transient
failures also leave events pending.

This operation accepts an explicitly supplied installation token and configured
gateway. Startup scheduling, credential refresh/signing, guidance/result delivery,
and GitHub clone completion still need wiring before full execution is available.

## Unused Python model and video helpers retired

Reference checks across tracked application, tooling, test, and documentation
sources found no runtime callers of `a2a_server/model_resolver.py`. Its unused
fallback-chain implementation is removed. This does not remove the model
configuration consumed directly by `a2a_executor.py`, or claim that executor
has migrated.

The Python Creatify client also had no application or tooling callers; its only
active usage examples were in `docs/video-demo-pipeline.md`. The web application's
Google and Facebook video-pipeline routes already use
`web/src/lib/creatify/client.ts`. The duplicate Python client is removed and the
examples now reference that existing server-side client. This is duplicate-code
retirement, not a native Rust implementation of Creatify. Provider calls and
external video generation were not executed as part of this removal.

The reference audit excluded archived source snapshots and the independent
`codetether-agent` repository. Historical changelog entries and source archives
are preserved. Screenshot capture remains a separate Python tool pending
migration. HTTP/SQL health probes, event/threshold rule callbacks, and the
optional Agents SDK runner also remain live Python paths and were not removed.

## Duplicate Python GitHub webhook path retired

Removed the unmounted `a2a_server/github_webhooks.py` router and its only
task implementation, `github_comment_tasks.py`. The application imports
`github_app.github_webhook_router`, implemented in `github_app/router.py`;
no runtime caller imports the retired router or task helper. Removed their
dedicated `test_github_check_failure_tasks.py` tests and the now-unused
`git_service.default_clone_dir` helper. Worker deployment settings named
`GIT_CLONE_BASE` remain because workers have their own configuration.

The mounted Python router, failed-check handling, progress reporter and
GitHub authentication remain until their native caller cutover is complete.
The native ingress is `postgres/github_webhook.rs`, mounted by
`postgres/conversation_runtime.rs`. This removes duplicate Python code; it
does not claim that the remaining GitHub integration has completed cutover.
`git_service.store_git_credential_record` remains for Forgejo's active caller.

## Python GitHub progress publisher retired

The configured native worker now has executable integration coverage with
PostgreSQL, OPA, real test RSA signing through a Vault gateway, installation
token exchange, progress publication, credential expiry, and restart duplicate
suppression. Removed `github_progress_service.py`,
`github_progress_reporter.py`, their Python server lifecycle callbacks, the
unused standalone `github_app_auth.py`, and the harvester's obsolete
`GITHUB_PROGRESS_ENABLED` setting. The mounted Python webhook package retains
its own authentication implementation.

The replacement requires `CODETETHER_GITHUB_WORKER_FILE` and an immutable
native GitHub admission. No task/run data was deleted. Legacy metadata-only
runs are not automatically trusted or enrolled; explicit migration for those
runs is still outstanding. The lift-and-shift removes the duplicate publisher
now, with this gap tracked rather than silently retaining Python execution.

## Python event-rule engine retired

Removed `a2a_server/rule_engine.py`, its server lifecycle callbacks, and the
fire-and-forget rule evaluation in both Python message brokers. Cron and
threshold evaluation already run in Rust; caller-produced events now use the
native MCP `publish_event` tool. The Rust path checks the authenticated tenant,
producer, workspace and OPA grants, persists the candidate rules and cursor,
and uses durable receipts to prevent duplicate task creation after retries.

This is a caller cutover: publishing on the old Python broker no longer
executes rules. It still delivers broker notifications. Clients that need
rules must call the native tool with `event_id`, `codebase_id`, `event_type`,
and `data`, repeating the same arguments while the returned status is
`pending`. `CODETETHER_EVENT_WORKSPACES` plus `CODETETHER_SERVICE_TOKEN_FILE`
enable restart recovery for events owned by that service identity. Recovery
never impersonates a different producer. The removed `RULE_ENGINE_ENABLED`
and `RULE_CHECK_INTERVAL_SECONDS` settings have no effect.

No rules, task rows, or audit history were deleted. `cron_dispatch.py` remains
because the Python perpetual-loop manager still uses it. Retired the Python
filter/health tests with the engine; native coverage lives in
`tests/support/rule_events.rs`, the rule-dispatch tests, and executable event
recovery tests. The remaining Python publishers and perpetual loops are still
part of the larger migration.

## Python perpetual-loop manager retired

Removed `perpetual_loop.py`, its lifecycle callbacks and the hosted Python
worker's direct feedback hooks. Removed its dedicated Python tests and
`cron_dispatch.py`, whose final caller was the loop manager. The Rust loop
worker handles authorized workspace polling, budget and iteration gates,
model downgrade, persona prompts, atomic iteration/task creation and audit
records. Native execution completion writes idempotent loop feedback; the
recovery worker handles UTC daily reset, orphan iterations and missed feedback.

Native startup now preserves `PERPETUAL_LOOP_POLL_SECONDS` and
`LOOP_DOWNGRADE_THRESHOLD`, with bounded validation before startup. Loop polling
requires `CODETETHER_LOOP_WORKSPACES` and a service token; maintenance additionally
requires `CODETETHER_RECOVERY_ENABLED=true`. This replaces the Python manager's
implicit global startup. Existing data is retained. Hosted Python execution
remains a separate pending migration and no longer calls the deleted manager;
immediate feedback belongs to native execution, with terminal-task reconciliation
available through the configured recovery worker.

## Python repository reconciliation timer retired

Removed the GitHub App terminal reconciliation timer and its server lifecycle
hooks. Removed its polling-only GitHub terminal scan, Forgejo failure and review
scans, and Forgejo agent cancel/retry scanner. Native GitHub workflow workers
perform review/fix/completion and recovery passes; the configured Forgejo
worker performs owner, recovery, handoff/control, publication and merge passes.
Polling-only Python tests were removed with the implementations.

`CODETETHER_GITHUB_WORKER_FILE` and `CODETETHER_FORGEJO_PUBLICATION_FILE` select
the native workers. Repository bindings and applicable review/recovery options
must be configured there. The former `GITHUB_APP_TERMINAL_RECONCILER_ENABLED`,
`GITHUB_APP_TERMINAL_RECONCILER_INTERVAL_SECONDS` and
`FORGEJO_AUTOMATION_RECONCILER_ENABLED` settings are retired. Native workers do
not discover arbitrary repositories from mutable Python task metadata. Legacy
rows without native enrollment remain a caller/enrollment cutover gap.

The synchronous Python GitHub terminal hook remains for hosted execution,
as do Forgejo webhook helpers and the task cancellation helper imported by
Python Temporal activities. Their tests remain. No task, admission, receipt,
or provider data was removed, and auto-merge still requires explicit native
configuration. This retires polling; it does not finish the webhook, Temporal,
or hosted-worker migration.

## Unused Python marketing HTTP client retired

Removed the 499-line `a2a_server/http_client.py`, its dedicated tests, and its
server startup/shutdown hooks. After the marketing service migrations, no
application code called its request or client accessors; only lifecycle hooks
and its own tests referenced it. The Python server no longer probes candidate
marketing URLs or opens an unused connection pool on startup.

Native integrations retain their own configured HTTP gateways, bounded
requests and durable publication/recovery behavior. This removes an unused
client rather than replacing native retry semantics with the old generic
retry loop. Other Python integrations still use `httpx`, so that dependency
remains until those callers move. The overall Python runtime is not yet retired.

## Native Keycloak transport diagnostic

Replaced `scripts/check_keycloak_transport.py` with the standard-library Rust
binary `codetether-keycloak-check`. It reuses the native bounded local HTTP
client, client-credentials exchange, and strict JWT envelope parser. The
operator supplies a local verified-TLS gateway, realm and public issuer;
request targets are constructed from validated realms rather than discovery
metadata. Service-token issuance now requires `--service-token` explicitly.

Four CLI tests exercise discovery-only behavior despite ambient credentials,
explicit token exchange, mismatched issuers, malformed JSON, redirects,
invalid configuration, form encoding and redacted output. The diagnostic
reports unverified token-issuer inspection as such; it does not claim to test
signature validity or browser login. No live identity provider was contacted.

## Python A2A router and SDK executor retired

Removed the legacy `a2a_router.py` and `a2a_executor.py` implementations and
their registration/imports in the Python server. The executor was the final
application importer of the Python A2A SDK, so that dependency is removed
from both runtime and documentation requirements. The SDK migration guide
is explicitly marked historical.

The native runtime handles A2A JSON-RPC at `/v1/a2a` and `/a2a/jsonrpc`, using
its 1.0 models and authenticated PostgreSQL execution store. This is a wire
migration: the removed Python REST binding and old method/payload format are
not compatibility aliases. Clients must use the native binding. The native
protocol tests cover validation and dispatch; runtime integration tests cover
authorized task operations, asynchronous/streaming submission and subscription.
The remaining Python root JSON-RPC server, agent wrappers and worker systems
are separate migration work. This removal does not claim completion of all
A2A features or of the overall application cutover.

## Native A2A context continuation

The native submission path now accepts context-only follow-ups, creating a new
execution while preserving the context returned for the original task. Context
identity is stored outside mutable worker metadata and protected against updates
by migration 146. History is loaded only from the authorized tenant/workspace;
new-task insertion rechecks root ownership. Read permission is required in
addition to the existing write and budget checks. History is bounded and
oversized contexts fail before dispatch.

This follows the distinction in the [A2A specification](https://a2a-protocol.org/latest/specification/)
between a new task in an existing context and a message to an existing task.
Same-task continuation and the other previously unsupported submission modes
remain separate work. Integration coverage verifies durable context projection,
original-result inheritance, metadata mutation resistance, cross-scope denial,
root reference integrity and duplicate-message suppression.

## Retire in-process Python SDK execution

Removed `a2a_server/agents_server.py`, `integrated_agents_server.py`, their
runner selection and the last `openai-agents` requirement. Native A2A task
submission, context follow-ups and worker dispatch now provide the execution
boundary instead of a second model runner inside the control plane. The old
SDK flag is rejected by argument parsing; it does not silently select another
server.

This is an intentional cutover of the unused demo variants, not a claim of
endpoint or SQLite-session compatibility. Their `/chat`, `/chat/stream`,
`/agents`, bundled demo tools and `SESSIONS_DB_PATH` setting are retired. No
local session database is deleted. The root Python server and its enhanced
agent variant remain separate migration work.

## Retire enhanced Python agent scaffolding

Removed the empty enhanced-agent registry, broadcast-acknowledgment handler,
server subclass, associated Python demos and tests, and the old Cypress
launcher. Their calculator, analysis, memory and media tools already reside
in native MCP. Named-agent dispatch and session continuity use the native
workspace-scoped task and session paths. The messaging guides now show the
existing Rust MCP client rather than Python subclasses.

The remaining Python runner only constructs its legacy echo server;
`--enhanced` and `--basic` selection flags are removed. Its multi-server demo
now describes the echo servers it actually constructs. Python process-local
broadcast subscriptions are deliberately retired, not emulated. This does
not remove the remaining Python root server, broker or worker implementation.

## Retire the Python distribution and console entrypoints

Removed root setuptools packaging, the `codetether` Python wrapper package,
its server/worker console entrypoints, the Python virtual-environment installers,
and the PyPI publishing workflow. No published package or installed environment
is deleted. This prevents future releases from reinstalling a Python command
under the same name as the separate Rust agent.

Installation guides and the chat widget's embedded setup instructions now point
to `rust-api` for `codetether-api`, and distinguish the `codetether-agent` repository.
The native API still requires configured identity, policy and PostgreSQL services;
its readiness gate remains incomplete. Remaining Python application modules and
requirements are retained for the ongoing migration, but are no longer packaged
as an installable CodeTether distribution.

## Remove the legacy Python worker

Removed the deprecated Python worker implementation, Python installer, JSON
configuration examples and `a2a-agent-worker.service` unit. `worker-legacy`
is no longer a Make target. The separate Rust agent remains the execution
implementation; the retained `install-codetether-worker.sh` and its native
systemd unit remain at their existing paths for deployment callers.

Corrected the retained installer's source and built-binary paths to resolve
`../../codetether-agent` from `legacy/agent_worker`. Worker documentation now
uses the native setup. Installed services and old data are not altered by
this change. The installer retains its explicit enabled-service migration
step; old Python JSON configuration and caches are not automatically imported.

## Retire the Python root JSON-RPC transport

Removed the old root and `/v1/a2a` JSON-RPC dispatcher, direct echo execution,
process-local task streaming and push-configuration handlers from the Python
server. The native `/v1/a2a` and `/a2a/jsonrpc` routes are now the only A2A
transport implementation. The obsolete `jsonrpcserver` requirement, subclass
demos, Python Cypress launcher and multi-echo-server command are removed.

The Python app still mounts remaining worker, webhook and incident routes;
its runner no longer advertises an A2A agent card or monitor UI. Existing
schema-startup changes remain intact. Native same-task continuation, blocking
submission and some other protocol modes remain explicit gaps, not silently
handled through the old Python fallback. Existing legacy task data is not
converted or deleted by this removal.

## Remove unused Python task-manager stores

The old root A2A transport was the last consumer of `TaskManager`,
`PersistentTaskManager` and `RedisTaskManager`. Removed their implementation,
package export, runner construction and obsolete in-memory manager tests. The
remaining Python app no longer accepts a task-manager or static-token callback
constructor argument. Authorization continues through its existing middleware.

The remaining Python runner uses an in-memory broker by default, with Redis
selected explicitly using `--redis`; it no longer probes task storage to choose
a broker. Native execution remains in the PostgreSQL task/claim pipeline.
Existing `a2a_tasks`, `a2a_push_notification_configs` and legacy Redis keys are
not dropped or imported by this removal. Rust Redis storage coverage retains
legacy-format reads, claim ownership, persistence and terminal-state invariants;
that storage adapter does not imply automatic adoption into native executions.

## Retire the Python message broker and global discovery

Removed the unused Python Redis/in-memory broker implementations, package
export, global `/agents` route, automatic server registration and their tests.
The runner no longer takes `--redis`; active Redis configuration belongs to the
native services. Model-reference normalization and task-run tests remain.
Native MCP registration/discovery and tenant-scoped broker events replace the
old process-local/global registry. Existing global Redis keys are not deleted
or adopted into a tenant automatically.

Native registry and broker integration tests exercise real Redis, including
registration, model metadata, expiry, tenant separation and event delivery.
Python webhook and worker routes remain mounted. Stopping that remaining app
now requests Uvicorn shutdown instead of only closing an obsolete broker.

## Remove the duplicate Python workspace cache

Removed the global `a2a:agent:workspaces:*` Redis cache from the remaining Python
monitoring adapter. GitHub and Forgejo workspace creation already persist their
records to PostgreSQL and no longer mirror them into a second store. Bridge
rehydration loads from PostgreSQL when its process-local entry is absent; a
missing record or database error does not revive an old Redis entry.

Native workspace access continues through its authorized PostgreSQL path.
This removes a duplicate Python persistence path without deleting existing
Redis keys or database records. The remaining Python bridge and webhook
implementations are still pending migration.

## Retire the Python agent-card builder

Removed the legacy agent-card builder and its unused server/agent configuration
models. The remaining Python application takes a name and description directly;
it does not build or advertise a protocol card. The runner retains explicit
`.env` loading before application imports. Python protocol data models remain
only where still referenced by other migration code.

Native validated A2A cards and tenant-scoped registry discovery are authoritative.
The removed Python fluent builder's capabilities and transport declarations are
not copied into native discovery. Existing native registry tests verify card
validation, round-tripping, model metadata and rejection of legacy or misnamed
cards. This does not retire the remaining Python webhook/worker routes.

## Remove the unused Python protocol model layer

Removed `a2a_server/models.py`, its unused `a2a_types.py` state mappings,
the model-only Python tests and the old Python A2A example CLI. After retiring
the Python transport, broker and task managers, no remaining application module
imports these models. The similarly named Temporal models are separate and
remain with that pending integration.

Native protocol models, state transitions and JSON-RPC errors are covered by
the Rust wire-model, protocol-error and A2A tests. The current authenticated
`SendMessage` example is in the getting-started quickstart; it replaces the old
CLI's legacy `message/send` payload. Removing Python model definitions does
not change stored task records or finish the remaining application migration.

## Native workspace session-access endpoint

Wired `POST /v1/agent/workspaces/{id}/session-access` to the existing native
workspace authorization helper and authoritative PostgreSQL resolver, then
removed the Python route module and its router mount. The response retains
`id` and `path`; errors use the native API's error codes. The route does not
create a session or grant a durable permission. Native session operations
continue to validate ownership independently on every request.

Integration coverage checks owned, foreign, missing and unusable-path
workspaces, absent credentials, HTTP method restrictions and no-store headers.

## Retire the unused Python decision-audit helper

Removed the unreferenced Python `log_decision`/`update_decision_outcome` helper
and its mock-only tests. Native loop and rule dispatch already write audit
records inside their state-changing transactions. Native task completion
settles pending decisions using tenant-matched terminal task rows, preserving
costs and previously settled outcomes. Existing audit data is unchanged.

The real PostgreSQL suite covers rollback when audit insertion or settlement
fails, tenant separation, retained costs, completion, cancellation, retry and
timeout outcomes. Its successful run at the session-access migration remains
applicable: no Rust implementation has changed since that run. This removal
does not assert that every remaining Python integration is migrated or that
all autonomous actions are now universally audited.

## Remove automatic Python workspace deletion

Removed the legacy bridge startup deduplication task and both database
helpers that deleted workspaces solely by matching filesystem path. Native
workspace listing groups duplicate records for display; the retired deletion
endpoint remains a 410 response. Startup must not erase unrelated workspace
records, which can share paths across tenants or worker machines.

No database rows or Redis keys are changed by this removal. Explicit authorized
workspace deletion remains a separate operation. Existing database migration
and configuration edits are preserved independently of this cleanup.

## Remove unused Python local-agent supervision

Removed the legacy bridge's subprocess launcher, port allocator, stop method,
provider-model HTTP client, binary path detection and unused configurable
initialization aliases. No live Python route called these paths after native
local-agent migration. Constructing the bridge no longer searches the host
filesystem or invokes `which` to find an executable.

The remaining bridge supports Python task/workspace persistence and callbacks
until its producers are migrated. Native local-agent runtime configuration,
process ownership and model discovery remain authoritative. The independent
Python hosted worker still requires its own migration; this cleanup does not
claim its subprocess execution has been removed.

## Retire standalone Python hosted execution

Removed the independently launched Python hosted worker, its sole-use Docker
sandbox helper and implementation-specific mocked tests. No remaining Python
application imports either module. Removed their Helm sandbox settings and
updated the notification and loop cutover instructions. Native registered
workers own queued execution; local interactive supervision is separate.

The task-run claim SQL regression remains because the stored function and its
routing columns remain part of the database contract. No stored rows, leases
or schemas are deleted. Native deployment verification and explicit worker
isolation remain necessary; this retirement does not claim end-to-end parity
for the old standalone pool or automatically move its in-flight jobs.

## Verify native authenticated discovery through completion

Extended the executable SPIFFE/PostgreSQL integration test to connect to the
worker SSE route using a signed fixture JWT-SVID, receive its durable queued
task and continue through claim, output, checkpoint heartbeat and completion.
The same test rejects anonymous and foreign-worker subscriptions and refuses
a new subscription after the worker is deactivated. Trusted-bundle rotation
and durable tenant binding checks remain covered.

The test passed against the actual Rust API executable and disposable
PostgreSQL; strict Clippy for the integration target also passed. Updated
worker documentation that incorrectly described these routes as inactive in
the executable. This is API-side evidence with a stubbed OPA response, not a
live SPIRE deployment or execution test of the separate worker binary.

## Remove the Python worker SSE runtime

Removed the Python SSE router, its process-local worker registry and visibility
helper, the server mount, and notification hooks in the bridge and persistent
queue producer. Native persistent discovery reads eligible committed tasks
from PostgreSQL on connection and every 15 seconds. It does not depend on a
Python process-local notification registry. Existing tasks and runs are retained.

The old connected-worker and codebase-advertisement URLs are retired. Native
worker discovery, worker registration and durable workspace registration are
the supported interfaces; the worker SSE feature guide lists their paths.
Implementation-specific Python tests were removed while retaining task-run
routing, database failure and worker-auth tests for remaining Python callers.

Validation: remaining Python worker/bridge tests, native stream replay,
connected-worker ownership, routing and synchronization suites. The signed
SVID executable test passed in the immediately preceding commit and exercises
unchanged native discovery through completion. This does not complete the
remaining Python webhook/Temporal migration or live worker deployment checks.

## Retire orphaned Python replay and worker queue helpers

After removing the Python SSE router, removed its unreferenced replay ring,
epoch/cursor decisions, event encoder, sequencer store, resume handshake,
bounded queue and worker-claim lookup helpers. Their standalone Python test
server and implementation tests are also retired. No remaining application
imports these modules. Historical source blob identifiers in the Rust fixture
provenance document remain valid and are retained.

Native replay tests retain cursor decisions, epoch/window resynchronization,
UTF-8 byte bounds, stable sequencing and unsequenced advisory events. Native
worker-stream tests exercise TCP delivery, concurrent publication/resume,
overflow disconnection and reconnect replay. Native routing and time-gate
fixtures preserve capability normalization and worker freshness cases. No new
protocol or Python runtime is needed for these contracts.

## Activate the native Rudder incident route

Mounted the existing Rust incident adapter at
`POST /v1/integrations/rudder/log-incidents`. It resolves the incoming identity's
tenant before selecting an explicitly enrolled GitHub repository, then requires
exact credential enrollment for tenant, workspace, repository and installation.
The existing Vault Transit signer and local GitHub gateway handle token refresh;
existing runtime checks reauthorize workspace access before signing and writes.

Removed the Python route and the worker-auth helper for which it was the last
application caller. Retained Python Keycloak audience and SPIFFE policy tests.
The native endpoint adds the required `Idempotency-Key` header; its durable
receipts prevent blind repeated publication. No existing incident data is removed.
Configuration and the client migration contract are in the Rust README.

Validation passed: 15 native incident tests (including mounted-route rejection
and exact credential enrollment), the full PostgreSQL HTTP runtime suite,
strict Clippy across all targets, 23 remaining Python authentication/bridge
tests, and a legacy-server import check. Live external publication was not run.

## Cut GitHub webhook intake over to Rust

Added failed-check normalization to the signed native intake path, covering
check runs, check suites and workflow runs with failed terminal conclusions.
The resulting context enters the existing durable PR-fix workflow. Native
checks retain repository enrollment, tenant authorization and body-digest
deduplication. Self-authored checks, successes, invalid IDs and ambiguous
multi-PR events do not dispatch work; diagnostic excerpts are bounded.

Removed the Python GitHub router, its private webhook dispatch package, the
failed-check helper and the uncalled installation-wide scanner. Shared helpers
used by Python Forgejo remain. Removed their dedicated Python tests and updated
the Forgejo CI file list, including older stale completion-module paths.
Installation welcome-response bodies and installation-wide scanning are retired
behavior, documented in the Rust README. Stored tasks and intake data remain.

Validation passed: 101 native GitHub tests, the signed PostgreSQL intake and
deduplication integration test, strict Clippy across all targets, 39 remaining
Python webhook/helper tests, a legacy-server import check, and CI YAML/path
validation. No live GitHub write or deployment was performed.

## Retire unused Python GitHub execution chain

Removed the uncalled GitHub dispatch and terminal-hook chain after native
webhook cutover: clone/build producers, review/merge actions, Checks, comments,
private-key authentication and cached secret lookup. No remaining application
caller enters this chain. Shared mention/routing helpers remain for Forgejo;
workspace.py and issue_review_task.py retain only workspace_id and
reviewer_verdict, respectively. AST comparison confirmed both retained
functions are unchanged. Their environment settings remain compatible.

Removed implementation-specific Python tests while preserving tests for
remaining shared helpers and queue admission. Validation: 105 Python tests
passed (two existing disposable-PostgreSQL tests skipped), 101 native GitHub
tests passed, and the remaining server/Forgejo/Temporal modules import. The
native HTTP PostgreSQL suite passed during the incident-route migration; no
Rust implementation changed in this cleanup. Existing stored work is not
deleted or automatically adopted, and the full migration remains incomplete.

## Native Forgejo workflow control transport

Added std-only Temporal cancel/retry transport using the existing `control`
signal and ForgejoControlSignal payload. A required run ID prevents controls
from following a reused workflow ID into a different execution. The remote task
and request IDs come from one source for the destination, envelope and payload.
Control and terminal signals share authorization-before-I/O, single-attempt
sending and receipt validation. No new protocol or dependency was introduced.

The Python control endpoint remains active: durable request admission, signature
verification, tenant routing and retry execution ownership must be connected
before retiring it. This change alone does not migrate the workflow worker or
activate a Rust HTTP control endpoint.

Validation passed: all five Temporal HTTP integration tests, including exact
cancel/retry payloads, pinned execution, invalid input and denied authorization;
strict Clippy across all Rust targets. No live Temporal mutation was performed.

## Authenticate native Forgejo control requests

Added the Rust control parser for the existing signed cancel/retry endpoint.
PR events and controls share the same constant-time HMAC verification. Controls
retain the five-minute timestamp window and produce a private, authenticated
value with the task, action, attribution, request ID and exact-body digest.
Missing request IDs from older senders get a deterministic digest ID. Unsigned
delivery headers cannot alter that identity. Strict integer types, bounded
strings and bodies, duplicate-key rejection, exact routing and ambiguous-header
rejection prevent malformed controls from reaching execution.

The parser grants no tenant authority and does not claim replay protection.
Durable admission and retry ownership checks are still needed before the native
control route can replace Python. No Python endpoint was removed in this step.

Validation passed: 22 Forgejo unit tests covering existing PR verification and
new control contracts, timestamp boundaries, tampering, aliases, malformed
inputs and deterministic legacy IDs; strict Clippy across all targets. No live
Forgejo or Temporal action was sent.

## Persist native Forgejo control admission

Added migration 147 and a std-only PostgreSQL admission transaction for verified
controls. It pins signed intent and execution destination under a tenant-local
request ID, assigns a globally unique Temporal request ID, and serializes
competing admissions. It loads and locks the current task, checks the tenant and
Forgejo/Temporal metadata, and runs caller authorization before admission and
again before commit. Reusing a request ID with another intent, task or execution
fails. Previously accepted receipts still require fresh task authorization.

This is durable admission only. Dispatch and retry ownership fencing must be
connected before retiring the Python HTTP control endpoint. The new table stores
no bearer tokens or private keys, and admission sends no external signal.

Validation passed: disposable PostgreSQL with all bundled migrations, exercising
pre/post-admission authorization denial and rollback, idempotent receipts,
conflicting action/task/run/namespace, cross-tenant rejection and ID isolation,
and revoked task provenance after acceptance. Strict Clippy passed for all
Rust targets. No live Temporal or Forgejo mutation was performed.

## Dispatch native Forgejo controls with issue ownership

Connected durable control admission to Temporal dispatch. A fresh transaction
resolves issue scope from the stored inbox and uses the same advisory lock and
supersession check as issue handoffs. The lock and task row remain held through
the network attempt and accepted-receipt commit. Retry always checks for newer
work; cancel takes the lock without the retry supersession restriction. Missing
intake evidence fails closed. Task provenance and caller authorization are
rechecked, including immediately before sending. Unknown responses retain the
same pending Temporal UUID and payload for retry; accepted replay still checks
authority. Public HTTP configuration and identity wiring remain to be connected.

Validation passed against disposable PostgreSQL: durable admission regression,
legacy/native issue-lock and supersession regression, and dispatch with missing
intake, newer work, competing locks, an uncertain HTTP response followed by an
identical retry, and authorized local receipt replay. The HTTP stub verified
that the issue lock remained held during both requests. Strict Clippy passed
across all targets. No live service mutation was performed.

## Activate native Forgejo control endpoint and retire Python handler

Mounted `POST /v1/webhooks/forgejo/agent-control` in the Rust runtime. Signature
verification and repository/tenant enrollment use the webhook configuration;
explicit task/run bindings and the service credential use publication
configuration. Missing and ambiguous bindings fail closed. Each operation
verifies the configured service identity, pins its subject and tenant, and
rechecks OPA `tasks:write`. Incoming bearer credentials and attribution text
cannot become the executing identity. Retry checks the existing issue pause
setting before dispatch; cancel remains available while paused.

Removed the Python HTTP handler, its control-signal helper and the uncalled
terminal-signal helper. Kept workflow handles required by remaining projection
code and preserved the Python inbox ownership regression. Removed only tests
specific to the retired Python control path. Existing tasks require explicit
configuration and intake evidence; there is no automatic legacy fallback.

Validation passed: native route tests for configured identity/destination,
signature/expiry, enrollment, ambiguity and error mapping; disposable-PostgreSQL
control dispatch/locking/retry integration; strict Clippy across all targets;
61 remaining Python webhook, projection and Temporal tests; and imports of the
remaining server/client/projection modules. The route test uses a dispatch stub;
the PostgreSQL dispatch test uses a local Temporal HTTP stub. A live deployment
and the remaining Python workflow migration are not claimed complete.

## Native Forgejo issue mention parser

Added signed issue/comment event normalization for the remaining Forgejo intake
migration. It shares existing HMAC verification and native mention rules,
including explicit work intent. It handles issue opening, newly added mentions
on edited comments, configured bot aliases, and human comments on bot-owned
issues. The resulting context omits repository credentials and provides no
payload-controlled API destination or tenant authority. Malformed IDs and
repositories fail closed. Python intake and dispatch remain until durable
native processing is connected; the new parser alone does not activate them.

Validation passed: three native parser tests covering both comment event names,
issue aliases, opening/edit behavior, bot aliases, human comments on bot-owned
issues, omission of raw repository secrets, malformed identities and signature
tampering; strict Clippy across all targets. No live provider action was sent.

## Durable native Forgejo issue intake

Added migration 148 and an immutable native issue queue, isolated from the legacy
Python dispatcher. Admission requires a workspace in the configured tenant,
rechecks caller authorization and pause controls before commit, and stores only
the parsed context plus fixed worker/model routing. Logical issue/comment keys
deduplicate hook fan-out independently of event aliases or unsigned delivery
headers; changed context or routing conflicts rather than replacing admitted
work. The runtime wrapper pins a verified service subject and tenant and checks
workspace write/automation authority. Public intake and native workflow consumer
wiring remain; no Python path was removed before its replacement can consume work.

Validation passed with disposable PostgreSQL and all bundled migrations:
foreign workspace rejection, authorization denial before/after insert with
rollback, duplicate event aliases, conflicting context/routing, fresh authority
checks on replay, and four concurrent deliveries creating one receipt. The
legacy Python inbox remained empty. Strict Clippy passed across all Rust targets.
No provider request or workflow execution was performed.

## Native Forgejo repository agent-task creation

Added std-only creation transport for Forgejo's existing first-party agent-task
API. Destination and token are explicit operator inputs; the payload preserves
operation, prompt, issue/PR references, head SHA and an idempotency key. Metadata
has fixed non-credential fields. Inputs are bounded and authorization precedes
I/O. Valid 200/201 receipts return a positive task ID and display URL; uncertain
responses never imply acceptance or trigger an automatic retry. The caller must
persist the exact payload/key before creating remote work. This is a dependency
of native issue handoff; the Python dispatcher remains until orchestration is
connected, and no new protocol was introduced.

Validation passed: three local HTTP integration tests covering the exact
repository endpoint and token authentication, fixed metadata, identical replay
after an uncertain response, invalid/denied requests before connection, and
malformed receipt rejection. Strict Clippy passed across all Rust targets.
No live Forgejo task was created.

## Durable Forgejo task-creation handoff

Added migration 149 and a PostgreSQL creation handoff from native issue intake.
It pins the exact creation payload, gateway and idempotency key before external
I/O, rejects changed requests and key reuse across different receipts, and
stores the confirmed Forgejo task ID. The workspace and admitted context are
rechecked with caller authorization before each phase; receipt locking
serializes creation. An uncertain response retains the committed intent for an
identical retry. Accepted replay remains subject to current authorization.

Only actionable fix requests enter this handoff. The caller must supply a
frozen, authorized requirements/checkout plan; this step does not activate a
queue consumer or claim remote task creation means the task executed. Python
workflow migration and native orchestration remain outstanding.

Validation passed with disposable PostgreSQL and a local Forgejo HTTP stub:
intent was visible to another connection before each HTTP attempt; an uncertain
response retried identical bytes; changed prompt and cross-receipt key reuse
were rejected; authorization denial prevented dispatch; accepted replay avoided
network I/O; and workspace reassignment revoked access. All bundled migrations
and strict Clippy across all targets passed. No live remote task was created.

## Resolve native Forgejo issue checkout plans

Added a read-only planner for the issue handoff. Repository, issue, branch and
PR snapshots come from an explicit local Forgejo frontend; the configured HTTPS
clone URL must match the repository response. Issue work reuses its existing
work branch or resolves the default branch and pins the commit. PR work requires
matching head/base repositories and an open, unmerged PR, then records the head
SHA and branches. Identity/branch/SHA checks fail closed and authorization runs
before and after each read. Requirements are retained as bounded text.

Plan persistence and the queue consumer remain to be connected. Cross-issue
related-PR selection has not been migrated by this step. No branch mutation or
workflow execution is performed by the planner.

Validation passed: four local HTTP integration tests covering existing/new
issue branches, pinned commits, PR head/base handling, fork rejection, mismatched
repository/issue/branch identities, invalid commit IDs, closed issues and denied
access. Strict Clippy passed across all Rust targets. No live Forgejo request
or mutation was performed.

## Freeze issue plans before native task creation

Added migration 150 and transactional plan resolution tied to the admitted
issue receipt. The first resolver stores a validated checkout and requirements
snapshot; subsequent attempts recheck workspace/tenant/routing authority and
return the snapshot without refetching moving inputs. The configured gateway
and clone URL are pinned. Stored plans are validated when loaded.

Connected creation to this ledger: remote task creation now rejects a missing
plan or mismatched issue, PR, commit SHA or gateway. The request's full prompt
and payload still become immutable in the creation ledger before external I/O.
Prompt generation, cross-issue PR reuse and consumer/orchestration wiring remain
unfinished; no Python dispatch path is removed by this step.

Validation passed with disposable PostgreSQL and a local HTTP stub: planning
from admitted context, saved-plan replay without refetch, missing-plan and
changed-head/gateway rejection, committed creation intent before HTTP,
identical retry after uncertainty, accepted replay after the server closes,
key-reuse conflict, and access revocation after workspace reassignment. Strict
Clippy passed across all targets. No live provider mutation was performed.

## Build native issue prompts from saved requirements

Added deterministic Rust worker-prompt construction using the saved checkout
plan and admitted comment/issue text. It preserves the Python dispatch intent:
implement the stated requirements, honor validation location and build limits,
report evidence honestly, preserve unrelated changes, and use the provisioned
Forgejo publication flow. The pinned source commit is explicit. Invalid inputs
or oversized combined prompts fail instead of dropping requirements.

Connected this builder to first-time remote task admission. Arbitrary replacement
prompts are rejected before a creation request is stored. Existing admitted
payloads remain replayable across template changes and retain exact-payload
checks. Related-PR reuse, the continuous consumer and native workflow execution
remain outstanding; Python dispatch still serves its remaining callers.

Validation passed: two prompt tests for deterministic issue/PR instructions,
preserved requirements and pinned inputs, invalid plan rejection and size
limits; the PostgreSQL/HTTP handoff test now rejects a substituted first-time
prompt and exercises the generated prompt through uncertain-send retry and
accepted replay. Strict Clippy passed across all targets. No live provider task
or message was created.

## Native related-PR discovery

Ported the related-issue title matcher and read-only PR search without regex or
HTTP dependencies. It retains the existing title-prefix/log-noise rules and
minimum identity length, searches only automation branch names, gives exact
issue ownership precedence and selects the oldest matching PR. Authorization
runs around each page read. Unlike a partial-list fallback, pagination failure
or the 20-page limit stops selection without returning an incomplete winner.

A returned candidate does not authorize branch adoption. Fresh PR validation,
source-issue versus target-PR plan fields, persisted selection and related-work
prompt instructions still need integration before Python lookup is retired.

Validation passed: the title-matcher unit test and three local HTTP integration
tests covering complete pagination, oldest automation PR selection, exact-issue
precedence, generic titles, denied access, malformed states/heads, failed pages
and the 20-page bound. Strict Clippy passed across all targets. No live Forgejo
request or branch adoption was performed.

## Connect related PRs to frozen plans and task creation

Integrated related-PR lookup into issue planning. Candidate adoption now fetches
the current PR and checks repository/fork ownership, open state, matching title,
branch and the exact discovered head. Head changes stop planning. Saved plans
separate the source issue from the selected PR and record the related issue;
old plans without that optional field still load. Existing plan replay preserves
the selection. The reuse-disable setting applies to new plans.

Prompt generation retains source requirements and names the existing PR/branch,
including the source issue commit reference. Creation validates the selected PR
and pinned head from the plan, and pause checks cover both source and target.
The background consumer and native workflow execution remain outstanding; no
Python call site has been removed before its consumer replacement is ready.

Validation passed: five planner HTTP tests including related adoption, changed
head rejection and explicit reuse disablement; PostgreSQL integration following
issue #9 through selection of PR #7/branch for issue #6, saved-plan reload,
prompt generation and remote-task creation; the existing ordinary-issue
creation/retry integration; and strict Clippy across all targets. Tests used
local provider stubs and disposable PostgreSQL, with no live branch adoption.

### Authenticated native issue stages

Added runtime methods for saved issue-plan resolution and durable Forgejo task
creation, sharing authorization with issue intake. Each callback validates the
locked workspace row and reauthenticates the pinned service subject/tenant before
checking automation, task, and workspace permissions. OPA receives the same
verified claims checked against the pinned subject, replacing intake's separate
second authentication. This includes replay of saved plans and accepted receipts.

The public issue route, background consumer, and native workflow execution remain
unfinished; this change does not retire the active Python dispatcher.

Validation: the scope unit test passed; the disposable PostgreSQL + real OPA
integration test `forgejo_issue_runtime_reauthorizes_plan_and_creation` passed.
It covers signed intake, related-PR plan persistence, remote creation through a
loopback Forgejo fixture, local accepted replay, revoked credentials, and a
workspace reassigned to another tenant. Strict Clippy passed for all targets.

### Recoverable native issue dispatch

Connected accepted issue receipts, saved plans, canonical prompt construction,
and durable remote creation in `Runtime::dispatch_forgejo_issue`. Callers no
longer need to reconstruct prompts or retain an in-memory creation request to
resume work. New keys include tenant/repository/receipt identity with unambiguous
JSON encoding before SHA-256. Already admitted payloads are decoded strictly and
reused exactly, preserving old templates and keys across restarts. The creation
ledger rechecks receipt bindings and saved-plan identity after reconstruction.

The dispatcher performs one attempt. Automatic scanning/scheduling and native
workflow execution remain pending; the active Python dispatcher is not yet
removed.

Validation: two dispatch unit tests passed (key separation and strict saved
payload reconstruction). The PostgreSQL/OPA runtime integration passed with a
503-then-201 Forgejo fixture, byte-identical retries, pending receipt inspection,
credential revocation, local accepted replay, and tenant reassignment. Strict
Clippy passed for all targets.

### Native issue queue consumption

Added `consume_forgejo_issue`, a bounded authenticated queue consumer over the
native issue inbox. It selects only due actionable receipts matching the trusted
routing binding and excludes confirmed remote creations. A session advisory
lock serializes consumers per tenant/repository/workspace across dispatch.
Migration 151 persists attempt counts and retry times, with exponential backoff
saved before network work. Process death releases the lock while retaining the
retry delay. The dispatcher continues to recover exact saved payloads.

Process background-loop/configuration wiring and native workflow execution
remain unfinished; no Python dispatcher is removed by this change.

Validation: the PostgreSQL/OPA runtime integration passed with consumer lock
contention, persisted attempt counts, a deferred receipt skipped until due,
503-to-201 recovery, successful-receipt exclusion, and credential revocation.
The first run exposed the shared query helper's transaction requirement; the
consumer now commits selection/backoff before dispatch. The corrected test and
strict Clippy for all targets passed.

### Start the native issue consumer with the application

The existing Forgejo background worker now accepts `issue_repositories` in its
operator configuration. Startup verifies the service identity for each tenant;
cycles reload credential files and consume one due receipt per repository under
the pinned subject. Authorization failure stops the worker; transient failures
remain eligible after durable backoff. Configuration requires bounded, unique
repository routing and a matching HTTPS clone URL with a loopback gateway.

This completes process-loop wiring for native issue consumption. Public issue
intake and the workflow after remote task creation are still pending.

Validation: all seven Forgejo configuration tests passed. The PostgreSQL/OPA
integration now starts the production `forgejo_worker::Worker` with an issue-only
configuration, observes it recover a pending creation, and verifies that the
thread exits after service credential revocation. Strict Clippy passed for all
targets. No live Forgejo requests were used; the provider fixture is loopback.

### Public native issue webhook intake

Connected signed issue-open and comment normalization to the existing public
Forgejo webhook route. The route uses operator-owned repository bindings and a
service credential read from disk; it does not forward the inbound bearer token.
Existing PR review handling remains in the same route. Accepted issue events go
to the isolated native inbox and are consumable by the configured background
worker. Replay reports duplicate without creating another receipt.

The Python issue path remains for now because native post-creation workflow
execution has not yet replaced it. This is native ingress wiring, not a claim
that the entire Forgejo workflow has been migrated.

Validation: the PostgreSQL/OPA integration now begins with the native public
webhook handler, checks queued/duplicate responses, rejects body tampering,
revoked authorization and an unenrolled repository, verifies the legacy inbox
is untouched, then runs the background worker through task creation. It passed,
along with 29 Forgejo-focused unit tests and strict Clippy for all targets.

### Native workflow decision state

Ported the workflow's stage decisions into a standard-library-only Rust state
machine: prepare/code, issue triage, review publication, bounded review/fix
rounds, review-owner recovery, standalone remediation, finalization, and retry.
The machine identifies the active/parent/review task and preserves completed
stage history. Event validation is atomic: rejected events cannot partially
mutate state. An admitted dispatch must return its task ID before a pending
cancel is applied; retry cannot advance the attempt until finalization is
acknowledged. Timeouts explicitly request task cancellation before failure.

This is the decision layer only. Durable state/effect transactions, event
receipts, scheduled deadlines, stage activities and control wiring still need
implementation before deleting the Python Temporal workflow.

Validation: five native workflow scenario tests passed, covering successful
issue review, two-fix exhaustion, review-owner recovery versus ordinary blocked
reviews, cancellation/retry acknowledgement ordering, stale task events,
timeouts, remediation, triage, and activity failure. Strict Clippy passed for
all targets. These tests validate decisions, not durable execution or live
Temporal interoperability.

### Durable native workflow history

Added the version-one workflow event codec and migration 152 journal tables.
The authorized runtime entry point initializes from a confirmed native remote
task receipt, checks immutable routing, and replays ordered events. Appends use
an expected revision under a row lock and record a unique event ID in the same
transaction. Exact duplicate delivery returns recovered current state; changed
payloads, stale revisions, and invalid transitions roll back. Read/replay also
requires current service and workspace authorization.

The history currently has a 10,000-event bound; checkpoint/archive support is
unfinished. Journal initialization covers issue-created fix workflows. The
runner still needs stage effects, event-origin verification, deadlines,
remediation admission, and automatic advancement. The Python workflow remains.

Validation: six workflow/codec tests passed. The PostgreSQL/OPA integration
passed initialization, ordered advancement, recovery on a fresh connection,
exact duplicate replay, changed-payload rejection, stale revision and invalid
transition rollback, concurrent writers (one commit, one conflict), credential
revocation, and tenant reassignment. Strict Clippy passed after two style fixes.

### Atomic native preparation admission

Added preparation task/run admission from the saved issue plan. The workflow
journal now supports an internal existing-transaction entry point, allowing
creation of a clone task, queued run, and `Dispatched` event in one commit.
Admission checks current workspace authorization, pause/cleanup controls and
FinOps budget, while serializing against active workspace/source-issue work.
Waiting-stage replays recover the same task/run rather than creating duplicates.
The metadata preserves the saved checkout inputs and configured worker/model.

Automatic invocation, worker completion observation and later workflow stages
remain unfinished. This does not yet replace the Python preparation activity.

Validation: the PostgreSQL/OPA integration passed late-authorization rollback
(with no preparation task left behind), successful clone task/run admission,
replay returning the same identifiers, saved checkout metadata checks, and
subsequent workflow event recovery/concurrency checks. Strict Clippy passed for
all targets. Worker checkout execution itself was not exercised by this test.

### Authoritative preparation completion

Added a runtime observer that derives preparation completion from the admitted
task and run. Under the workflow transaction it checks task/run ownership,
repository, receipt, attempt, stage and remote-task association, then appends the
terminal event only for matching terminal statuses. Pending work remains waiting;
mismatched terminal state and changed provenance fail without advancement.
Repeated observation after advancement is a no-op. Cancellation acknowledgement
requires the admitted task/run to be terminal as well.

The observer is not yet automatically scheduled and does not issue cancellation
requests. Later stage admission and the complete native runner remain pending.

Validation: PostgreSQL/OPA integration passed pending-state observation,
changed-repository rejection, task/run terminal mismatch without journal
advancement, confirmed completion, and repeated-observation deduplication. The
existing preparation admission, journal recovery and concurrency checks also
passed. Strict Clippy passed for all targets.

### Schedule native preparation and completion observation

Connected a bounded workflow scan to each configured issue-consumer cycle. The
scan visits confirmed receipts using a cursor (32 per page), recovers their
journal state, and admits preparation or observes its terminal state according
to the phase. Authorization is rechecked per action. Ordinary errors are reported
per receipt so later work can progress; authorization rejection stops the worker.

This wires preparation and its completion observation into startup. Code-stage
admission and later stages, cancellation execution, and deadline scheduling
remain unfinished; the runner currently leaves those phases untouched.

Validation: PostgreSQL/OPA integration passed with the production worker
creating preparation automatically, stopping on credential revocation, then
restarting to observe fixture task/run completion and advance to code. It also
checks empty cursor continuation, preparation replay without duplicate tasks,
provenance rejection, and journal replay/concurrency. Strict Clippy passed for
all targets. Task execution is simulated by database status updates in this test.

### Admit the native code stage

Generalized the atomic direct-stage admission path to support code after
preparation. Code admission requires the completed preparation task/run and
validates its receipt, attempt, repository and checkout metadata against the
saved plan. It creates a queued build run with the exact persisted creation
prompt and parent task identity, and commits the dispatch event in the same
transaction. Existing admission guards and replay behavior are shared.

Automatic invocation, code terminal observation, triage prompt enrichment and
later stages are still pending. This change does not yet delete the Python
code activity.

Validation: the PostgreSQL/OPA integration passed parent-branch mismatch
rejection, late-authorization rollback without an extra task or journal event,
queued build admission, exact saved-prompt reuse, and stable task/run replay.
The existing worker-driven preparation and completion checks passed as well.
An initial integration failure exposed a missing agent-type SQL parameter in
the generalized insert; it was fixed before the passing run. Strict Clippy
passed for all targets.

### Schedule code and observe its completion

Extended the direct-stage observer to code with stage-specific task type,
event identity and parent-link validation. The existing background scheduler
now handles code admission and terminal observation, preserving the same
transactional journal and replay checks as preparation. A successful result
moves to the workflow's triage or review phase.

The triage/review activities, later fix stages, cancellation execution and
deadline scheduling remain unfinished. Worker execution is still through the
normal queued-task path, not an in-process code runner.

Validation: PostgreSQL/OPA integration passed scheduled code admission,
pending-state observation, changed-parent rejection, terminal task/run mismatch
rejection, scheduled advancement to review, and repeated-observation no-op.
Existing preparation, rollback, replay and concurrent-journal checks also
passed. Strict Clippy passed for all targets. The test simulates worker results
through task/run status updates; it does not claim live checkout/build execution.

### Native triage parsing and evidence

Added the standard-library triage parser, read-only Forgejo discovery, and prompt
builder. Parsing retains last-recognized-line semantics and conservative
`proceed` fallback for missing or invalid duplicate targets, while bounding
result/reason sizes. Discovery retains the existing four-page-per-resource
budget and top-15 title-similarity suggestions, with per-request authorization,
fixed configured routing, stable tie breaking and explicit error outcomes.

No issue-closing action is connected yet. Fresh duplicate target validation,
durable publication effects, code-prompt integration, and workflow advancement
remain necessary before the Python triage path can be removed.

Validation: three native triage tests passed, covering parser edge cases,
ranked HTTP discovery and prompt fields, failed/malformed HTTP responses, and
authorization denial before network access. The discovery fixture was corrected
to expect Forgejo's existing `token` authorization scheme. Strict Clippy passed
for all targets. No live provider calls or issue mutations were performed.

### Freeze triage prompts before code admission

Added migration 153 and a context-preparation operation that freezes triage
suggestions under the workflow lock. The scheduler calls it before code
admission. Non-PR code admission requires the saved prefix and appends the
original remote-creation prompt unchanged; PR-targeted work retains its original
prompt. Provider failures persist the legacy no-enrichment fallback, while
authorization errors propagate and cannot create a fallback record. Saved
contexts recheck binding/authorization and reject changed destinations.

Verdict application, fresh duplicate validation, and durable closing/comment
publication remain unfinished. The Python triage activity is still required.

Validation: both scoped PostgreSQL tests passed. The ordinary-issue test
checks authorization rejection, saved candidate text, replay with the provider
stopped, destination-change rejection, and the exact prefix-plus-request stored
on the build task. The PR-targeted runtime/OPA/worker test remains green. Strict
Clippy passed for all targets.

### Native issue observation and closure transport

Added fixed-destination Forgejo issue observation and single-attempt closure
operations for the upcoming triage effect runner. Observations distinguish 404
from provider/authentication failures and validate the exact issue number and
state. Closing sends only the closed-state patch and requires a matching closed
receipt; failed or malformed write responses remain outcome-unknown. Both
operations refresh authorization before network access. A caller must persist
its intent and explanation before closing, and must reconcile ambiguous writes.
This transport alone does not apply triage verdicts or replace the Python
activity; the durable comment/closure ledger and workflow wiring remain open.

Validation: three transport fixture tests passed, covering correct/mismatched
receipts, missing issues, provider failures, denied access and invalid IDs.
No live Forgejo issue was changed.
Strict Clippy passed for all targets.

### Native triage explanation delivery

Added typed triage comments to the shared Forgejo comment transport, preserving
the Python duplicate/not-needed explanations and `codetether-triage` marker.
The constructor rejects proceed/self-duplicate decisions, invalid IDs, multiline
reason injection and embedded reserved markers. Recorded text can be restored
without rerendering a newer template. Triage reconciliation requires the exact
recorded body and a complete bounded comment scan; altered or duplicate marker
matches fail closed. Submission makes one POST and checks its exact receipt.
Existing terminal-comment behavior remains covered by the same transport suite.

Nine comment tests passed, including the three new triage rendering,
reconciliation and POST tests. Durable intent storage and workflow execution are
still required before retiring the Python triage activity. No live comments
were posted.
Strict Clippy passed for all targets.

### Persist native triage decisions

Migration 154 adds a triage intent keyed by tenant, repository, inbox receipt,
and workflow attempt. Preparation reads the completed build task and run under
locks, validates their workspace and workflow identity, and freezes the verdict,
duplicate target and exact comment body. The saved Forgejo gateway and issue
plan must match. The workflow journal serializes first preparation. Subsequent
calls reauthorize and retain the original intent even if the task result changes.
A self-duplicate becomes proceed, matching the legacy no-closure behavior.

This is intent preparation only. Fresh duplicate eligibility checks, durable
comment/closure attempts and applying the resulting workflow event remain to
be wired before the Python triage activity can be removed.

Validation: the scoped PostgreSQL task-creation/workflow test passed with added
checks for premature preparation, late authorization rollback, exact replay,
changed destination rejection and task identity tampering. No remote mutation
occurs during intent preparation.
Strict Clippy passed for all targets.

### Resolve triage eligibility in the native workflow

The workflow scheduler now resolves its Triage phase from the durable intent.
An ordinary proceed verdict advances to review atomically with the workflow
journal. Duplicate verdicts query the configured Forgejo gateway for the exact
target issue: missing or closed targets advance to review, while an open target
retains the pending closure intent. Provider failures defer resolution rather
than changing its meaning. Authorization is rechecked before the lookup and
before journal mutation; task, workspace and workflow locks are retained.
Repeated calls after advancement do not query the provider again.

Not-needed verdicts and confirmed open duplicates still await durable comment
and closure delivery. They remain in Triage, without falsely reporting success.

Validation: the scoped PostgreSQL workflow test passed. It covers an open
duplicate retaining its closure intent, provider failure without advancement,
late authorization revocation rolling back advancement, a closed duplicate
advancing via the actual scheduler, and repeat resolution without provider I/O.
Strict Clippy passed for all targets.

### Deliver triage explanations through a durable reservation

Migration 155 records each workflow attempt's triage comment reservation and
confirmed remote comment ID. The scheduler invokes delivery for closure-worthy
intents. Reservation commits before network access, then delivery reacquires
the workflow and task locks, revalidates the saved intent and destination, and
checks a duplicate target is still open. It searches for the exact saved comment
before issuing at most one POST. Replays of an unresolved reservation perform
read-only reconciliation; an absent comment never permits a second POST. A
confirmed receipt replays locally after authorization checks.

This deliberately leaves an unresolved reservation pending if no remote receipt
can be found, including a crash before submission. Issue closure and the final
triage workflow transition are still not implemented. The Python activity
therefore remains until the full replacement executes and verifies those steps.

Validation: the scoped PostgreSQL workflow test passed with a failed POST,
read-only empty reconciliation, subsequent exact-comment recovery, receipt
replay without the provider, authorization denial and destination-change
rejection. The fixture observes exactly one POST across these attempts.
Strict Clippy passed for all targets after simplifying a nested condition.

### Close triaged issues and commit the workflow outcome

Migration 156 records durable closure attempts. The scheduler now requires a
confirmed explanation comment before starting closure. It commits the attempt,
then revalidates the intent and authorization under workflow/task locks. A fresh
attempt observes the source issue and, for duplicates, rechecks the target is
open before issuing a single closed-state PATCH. An uncertain attempt only
observes the source issue on retry; it never repeats PATCH. Observing the desired
closed state confirms completion without attributing the closure to a specific
actor. Confirmation and the Triaged workflow event commit together.

The resolver now preserves pending closure reconciliation even if the duplicate
target changes afterward. Successful triage enters workflow finalization; the
remaining native finalization/review/fix execution still needs implementation.
The Python workflow and its triage activity remain until those callers retire.
As with comment reservations, an unresolved close that is still open requires
reconciliation rather than an automatic repeated write.

Validation: the scoped PostgreSQL workflow test passed both normally and with
`FORGEJO_TRIAGE_CLOSE=1`. The closure case rejects missing comment receipts,
exercises scheduler-driven failed PATCH and read-only retries, then confirms
closure and enters finalization exactly once. The normal case still advances
a closed duplicate to review. No live Forgejo issue was modified.
Strict Clippy passed for all targets.

### Native finalization lifecycle transport

Added a terminal workflow projection that sends only status and active task ID
to the configured Forgejo task endpoint. It permits an empty active ID for a
workflow that terminates before stage admission, without inventing a session.
The read-back operation checks the exact remote task ID and terminal pair;
submission makes one PATCH and requires the exact projected fields in its
receipt. Existing session, result and error fields are not included in the
patch. Both operations require a fresh authorization callback before I/O.

Three fixture tests passed for matching/mismatching receipts, provider errors,
field preservation, early workflow termination and denied calls without network
access. Durable finalization intent/receipt storage and the terminal workflow
comment still need to be wired before the runner can finish this phase.
Strict Clippy passed for all targets.

### Persist and publish workflow finalization status

Migration 157 records the terminal projection per workflow attempt, including
its configured gateway, remote task, active local task and status. The scheduler
now publishes this status in the Finalize phase. It derives the projection from
the authorized workflow journal and verifies any active task belongs to the
same tenant, workspace, receipt and attempt. The reservation commits before I/O;
execution reacquires those checks and holds locks through receipt persistence.
An uncertain write permits read-back only, and confirmed projections replay
locally while still checking authorization and destination consistency.

Status confirmation intentionally does not append Finalized. The completion
comment must still be delivered before the workflow can finish or enter its
retry window. Review/fix execution also remains unfinished.

Validation: the PostgreSQL workflow test passed with `FORGEJO_TRIAGE_CLOSE=1`.
It exercises scheduler-driven status publication, one failed PATCH followed by
read-only reconciliation, local confirmed replay, denied authorization, changed
destination rejection, and retention of the Finalize phase pending its comment.
Strict Clippy passed for all targets.

### Native workflow completion explanations

Added workflow completion comments rendered only from a Finalize-phase state.
They preserve the deployed `codetether-temporal:<task>:<attempt>` marker while
describing the native workflow without calling it Temporal. Failed outcomes
include the legacy fixed explanations, completed stages and last task ID.
Unrecognized errors are only echoed when they are bounded identifier strings;
other exception text is replaced with a generic explanation. Saved comment
bodies can be restored across template changes. Delivery and reconciliation use
the existing bounded comment transport and require an exact body match.

Eleven comment tests passed, including workflow failure rendering, marker and
attempt validation, suppression of raw exception text, successful submission,
exact reconciliation and rejection of altered explanations. Persistence of the
completion comment and the final workflow transition remain to be connected.
Strict Clippy passed for all targets.

### Commit completion comments with Finalized

Migration 158 persists the exact completion-comment body and target issue for
each workflow attempt. Delivery requires the matching confirmed terminal status
projection. The comment reservation commits before provider I/O; the runner
then reauthorizes, reconciles an exact existing comment or makes its single POST,
and commits the confirmed comment ID together with the Finalized journal event.
The scheduler invokes this after status projection. Successful workflows can
now reach Done through this path; failed/cancelled state follows the existing
retry-state transitions. A repeat call after finalization performs no network I/O.

This completes native triage-to-finalization execution, but native review/fix
execution, cancellation delivery and retry-window scheduling still need work.
The Python workflow remains until its remaining execution paths are replaced.

Validation: the PostgreSQL workflow test passed with `FORGEJO_TRIAGE_CLOSE=1`.
The scenario now exercises failed completion POST, empty reconciliation,
subsequent exact-comment recovery, atomic receipt plus Finalized, Done at
revision six, and replay without the provider. It also retains the preceding
uncertain creation, triage comment, issue closure and final-status checks.
Strict Clippy passed for all targets.

### Cancel unclaimed native preparation and code work

The scheduler now handles Cancel for preparation/code with an atomic pending
cancellation path. Under the workflow and task/run locks it verifies the exact
binding, stage, attempt and remote task; only pending/queued work with an
unleased queued run is cancelled. It rejects multiple active runs, updates both
task and run, settles the decision audit, and appends the cancellation
acknowledgement in one transaction. Final authorization failure rolls it all
back. Terminal work still follows the existing observation path.

Claimed/running work remains pending cancellation until the worker termination
protocol is wired. This change does not claim to stop a running process. Review
and fix cancellation also remain dependent on their native stage integration.

Validation: the scoped PostgreSQL test passed with `FORGEJO_CANCEL_PENDING=1`,
covering claimed-work deferral, late authorization rollback, scheduler-driven
cancellation of both records and replay without a second event. The same test
also passed with `FORGEJO_TRIAGE_CLOSE=1`, retaining the full triage-to-Done path.
Strict Clippy passed for all targets.

### Expire native retry windows from durable finalization time

The scheduler now expires AwaitRetry after 168 hours, matching the seven-day
legacy workflow window. The deadline comes from the latest committed Finalized
event and the PostgreSQL clock; restarts and subsequent cancel signals cannot
reset it. The timer uses the same workflow lock and authorization path as retry
signals, then commits RetryWindowElapsed atomically. Already advanced workflows
are no-ops, and a retry after Done is rejected by the state machine.

Running-worker cancellation and review/fix execution still require native
integration. This timer does not change their unfinished status.

Validation: the PostgreSQL workflow test passed with
`FORGEJO_CANCEL_PENDING=1`, including fresh-window no-op, an aged finalization
receipt, a later cancel signal, late authorization rollback, scheduler-driven
expiry, exact replay and rejection of a retry after expiry. The timer portion
uses a synthetic Finalized event to isolate timing from remote publication.
Strict Clippy passed for all targets.

### Enforce native stage wait deadlines

The scheduler now checks the seven-day stage deadline after observing a waiting
preparation or code task. Timing uses the committed Dispatched event for the
active task and the PostgreSQL clock, so process restarts do not reset it. An
expired wait appends StageTimedOut under the workflow lock, entering cancellation
with a failed outcome. Expiry does not itself change task/run status or claim the
worker stopped; cancellation acknowledgement remains a separate step.

The timer works for the state machine's waiting stages, while scheduler wiring
currently covers preparation and code. Review/fix wiring and running-worker
termination remain outstanding.

Validation: the PostgreSQL workflow test passed with `FORGEJO_STAGE_TIMEOUT=1`.
It verifies fresh-deadline no-op, late authorization rollback, scheduler-driven
timeout, unchanged task status until cancellation, subsequent queued-run
cancellation, failed finalization and replay without a duplicate timeout event.
Strict Clippy passed for all targets.

### Resolve work branches for native review dispatch

Added read-only PR discovery for an issue workflow that knows its work branch
but has no PR number yet. It scans open PRs through an empty page, tolerating
server page-size caps, and requires an exact branch in the configured source
repository. Same-named fork branches are excluded. Duplicate IDs, multiple
matching PRs and incomplete scans fail rather than selecting arbitrary work.
The selected PR is freshly fetched and revalidated before returning its head.
The scan is capped at 100 pages and stops starting requests after 30 seconds;
each individual request also retains the transport timeout.

This supplies branch resolution for the forthcoming workflow review handoff.
Atomic native review admission/attachment to the issue journal remains open.

Validation: four branch-discovery tests passed after adding the time budget.
They cover short-page pagination and fresh PR reads, fork exclusion, duplicate
or ambiguous results, changed branch identity and denied/invalid requests
without network access. No live Forgejo repository was accessed.
Strict Clippy passed for all targets.

### Persist native workflow review targets

Migration 159 stores the selected PR snapshot per completed code/fix parent.
Selection requires the authorized workflow to be dispatching review and checks
its parent task, tenant, workspace, attempt, branch and remote task binding.
A configured PR number is freshly checked against the expected repository and
branch; issue-only plans use bounded branch discovery. The selected head is
frozen for replay, and unchanged fix heads are rejected. Saved targets are
revalidated against routing but do not silently refresh to a different commit.
Review admission must still validate the pinned head before executing.

This checkpoint is not yet review admission. The Python issue path also creates
a PR when the pushed branch has none; that publication path and native
review-owner attachment remain required migration work.

Validation: the scoped PostgreSQL workflow test passed with added denied-access,
branch lookup, exact-head persistence, replay with the provider stopped and
changed-destination checks. No live Forgejo repository was accessed.
Strict Clippy passed for all targets.

### Atomically admit direct workflow reviews

The native scheduler now turns a saved review target into a direct review task,
queued run and Dispatched event in one transaction. Admission revalidates the
completed parent task/run and workflow identity, checks repository pauses,
refreshes the PR against the saved branch and head, and applies tenant budget,
cleanup and duplicate-work guards. It uses the existing review prompt builder,
adds native workflow/run metadata, and preserves the configured worker/model.
A replay returns the same admitted task and run.

This integrates direct review execution only. Review observation/publication,
review-owner orchestration, fix dispatch and missing-PR publication still need
to be connected before the Python workflow can be retired.

Validation: the scoped PostgreSQL workflow test passed, including changed-head
rejection, late authorization rollback with unchanged task count, scheduler
admission, same-task replay, and checks of the saved review head, parent,
workflow receipt and queued run. No live review was dispatched.
Strict Clippy passed for all targets.

### Observe native direct-review results

Direct review tasks now feed their authoritative task/run terminal state back
into the workflow. Observation validates the saved PR number, branch and head,
parent task and workflow identity before parsing the existing review verdict
format. It records the terminal event with a review-round-specific ID; successful
review execution enters PublishReview rather than treating the verdict as merge
permission. Direct reviews also use the existing wait deadline and unclaimed
cancellation paths. Review-owner tasks are excluded from this direct observer.

Review publication and the fix loop still need native workflow wiring. This
change does not publish a remote review or claim a pull request was approved.

Validation: the PostgreSQL workflow test passed with pending-review no-op,
completed-task/queued-run rejection, changed-head rejection, late authorization
rollback, scheduler-driven terminal observation, persisted approved verdict and
replay without a second event. The resulting phase is PublishReview.
Strict Clippy passed for all targets.

### Publish direct reviews from the native workflow

The scheduler now bridges PublishReview to the existing durable Forgejo review
publisher, preserving its single-attempt submission, exact reconciliation and
confirmed own-PR rejection fallback. The workflow lock stays held while the
publisher checks the current task against the recorded terminal verdict and
saved PR/head/parent identity. A confirmed publication appends Published; if that
journal commit fails, the independent delivery receipt supports replay without
a second review. Changed verdicts are rejected before publication.

This connects direct review publication, not merge authorization. Fix dispatch,
review-owner orchestration, missing-PR publication and running-worker
termination remain migration work.

Validation: the PostgreSQL workflow test passed with changed-verdict rejection,
scheduler-driven failed review POST, empty read-only reconciliation, recovery
of the exact published review, stored review ID, transition to completed
finalization and replay without further provider access.
Strict Clippy passed for all targets.

### Direct workflow fix admission

The native scheduler now admits a fix after a confirmed request for changes.
Review and fix admission share the tenant lock, workspace and budget checks,
task/run creation, and atomic Dispatched event. Fix admission checks the saved
PR head against Forgejo, requires the delivered review receipt to match the
current evidence, and applies the existing per-head fix history limit.
Replaying admission returns the existing task/run without contacting Forgejo.
Fix completion observation, owner review orchestration, missing-PR publication,
and running-worker termination remain migration work.

Validation: PostgreSQL workflow integration passed for both APPROVED and
CHANGES_REQUESTED publication. The fix case covers a changed PR head, late
authorization rollback, scheduler admission and replay with no duplicate task.
Strict Clippy passed for all targets.

### Direct workflow fix completion

The native scheduler observes fix task/run terminal states and advances a
completed fix to review with that fix as its parent. Observation verifies the
workflow attempt, review parent, saved PR head and branch, tenant, workspace,
and remote task identity. Fix terminal event IDs include the fix round so a
second fix can complete within the same workflow attempt.

Fix waits use the existing stage deadline. Cancellation only terminates an
unclaimed queued run; a running run still requires worker acknowledgement.

Validation: PostgreSQL integration passed for fix completion, mismatched parent
rejection, task/run status disagreement, authorization rollback, terminal-event
replay, fix timeout and queued cancellation, plus the existing approval path.
Strict Clippy passed for all targets. Review-owner orchestration, automatic
creation of missing PRs, and active worker cancellation still need migration.

### Native issue PR publication transport

`forgejo::issue_pr` prepares a PR from the configured Forgejo repository's
remote task, open source issue, pushed branch, default branch and comparison.
It rejects mismatched task/issue/branch bindings, disabled PRs, an empty diff,
and a comparison that does not contain the pushed head. The branch is read
again after comparison and immediately before publication. The PR body names
the observed evidence and explicitly does not claim tests or CI passed.

Publication performs one POST and accepts only an open PR receipt matching
the repository, source branch, head and target branch. Ambiguous responses
remain unknown outcomes. This transport does not yet replace Python's PR
publisher: durable reservation, reconciliation and workflow wiring are still
required before enabling it in the native scheduler.

Validation: four transport tests passed, covering successful creation, unknown
write outcomes, mismatched repository/base receipts, stale heads, empty diffs,
incorrect remote task bindings, and authorization revoked before reads or
before POST. Strict Clippy passed for all targets.

### Durable issue PR publication at review startup

Review target resolution now prepares and creates a missing PR for a completed
issue code task. Migration 160 stores the prepared request before any POST.
The reservation is unique per tenant/repository/issue, and an advisory lock
serializes discovery and publication. The workflow and workspace authorization
are checked again after the reservation commits.

Only the invocation that created the reservation may send its first POST.
Subsequent calls reconcile by branch and verify the stored head and base before
recording the PR number and review target. An empty lookup after an uncertain
POST does not permit another POST. A crash between reservation and POST can
therefore require explicit reconciliation; it is not treated as proof that
nothing was sent. The existing Python publisher remains until its callers are
retired with the remaining Python workflow paths.

Validation: PostgreSQL integration passed through uncertain PR creation,
read-only reconciliation, durable confirmation, review admission/publication,
and the fix cycle. A nonterminal code run is rejected before provider access.
The existing-PR approval path and strict Clippy for all targets also passed.

### Native signed workflow control admission

Migration 161 adds a request ledger for native Forgejo workflow controls.
Admission resolves the signed remote task through tenant/repository creation
receipts, verifies the configured workspace binding, and appends Cancel or
Retry together with the request receipt in one transaction. An identical
replay returns the current workflow snapshot without applying the control
again. Reusing a request ID for different signed content is a conflict.

The authenticated runtime entry point reuses the pinned service subject and
workspace authorization checks. The HTTP control route still needs native
workflow discovery/routing before its Temporal dispatch can be retired.

Validation: PostgreSQL integration passed with a verified signed cancel,
late authorization rollback, unknown task rejection, conflicting request-ID
reuse, queued cancellation, retry into a second workflow attempt, and replay
of the old cancel without affecting that attempt. Strict Clippy passed for all
targets. No Temporal service was used by the native control test.

### Native HTTP workflow controls

The signed `/v1/webhooks/forgejo/agent-control` route now dispatches directly
to the native control journal. It uses `issue_repositories` shared with issue
workflow execution; tenant, repository, workspace, worker and model must agree
with webhook enrollment. Per-task Temporal configuration is no longer used
by this route. The signed payload and successful response format are unchanged.

Native admission resolves the remote task across all enrolled candidates in
one transaction and rejects ambiguous IDs before applying an event. Service
subject and workspace authorization remain pinned across repeated checks.
A successful response acknowledges durable control admission; it does not
claim that a running worker has terminated.

Validation: the native HTTP route test passed for signed requests, configured
service credentials, enrollment mismatches, expiration and error mapping.
PostgreSQL integration passed for the same remote task ID in two repositories
(rejected), native cancel/retry, rollback, and replay after a new attempt.
Strict Clippy passed for all targets. The route no longer calls Temporal.

### Native workflow attachment to a shared review owner

Migration 162 records each workflow's association with an existing review
owner, including the owner's workspace and review attempt. Attachment checks
the completed parent task/run, saved PR target, current head and canonical
owner identity. Separate callbacks authorize the workflow and owner workspaces.
The association and Dispatched event commit together. The shared owner's
metadata remains unchanged, and no duplicate task or run is created.

This adds the authenticated attachment primitive. Scheduler selection, owner
completion observation and owner-specific publication/fix progression still
need wiring before the Python workflow's owner branch can be removed.

Validation: PostgreSQL integration passed for a missing owner, revoked owner
workspace authorization, moved PR head, late authorization rollback, atomic
attachment, replay without provider access, unchanged owner metadata, no extra
run, and rejection of a changed owner attempt. Strict Clippy passed for all
targets.

### Consuming shared owner results

The native owner-result adapter checks the attached owner and attempt against
the saved PR target. It advances a completed review only after both review and
commit-status delivery receipts exist and the published decision agrees with
the task's verdict, result and terminal status. BLOCKED owners retain their
failed status while supplying the owner-specific blocked verdict to the
workflow. Publication progression consumes those existing receipts without
posting a duplicate review.

Owner scheduler selection and the owner-specific fix, cancellation and
finalization paths remain migration work; this adapter is not yet selected by
the regular scheduler.

Validation: PostgreSQL integration passed for approved and blocked owners,
working-owner no-op, missing/unpublished decision rejection, late authorization
rollback, tampered result rejection, and repeated observation/publication.
The approved case reaches completed finalization; the blocked case reaches
owner fix dispatch. Strict Clippy passed for all targets.

### Shared-owner workflow finalization

Terminal status and completion-comment delivery now accept a workflow's
attached review owner as its active task. They validate the owner identity and
association, then validate workflow provenance on the associated code/fix
parent. The remote terminal projection still identifies the active owner task.
The owner does not acquire workflow-specific metadata and is not modified.

A later attempt of the same shared owner does not invalidate the terminal
result already recorded in this workflow's journal. The usual durable status
and comment receipts still gate the Finalized event.

Validation: the shared-owner PostgreSQL case reached Done through scheduler
status/comment delivery, rejected a mismatched owner workspace, and left a
newer owner attempt unchanged. The existing non-owner triage finalization case
also passed, including uncertain-write reconciliation. Strict Clippy passed
for all targets. Owner scheduling, fixes and cancellation remain migration work.

### Cancellation of unclaimed owner review work

The owner cancellation adapter now has a `cancel_unclaimed` entry point for
workflow cancellation. It locks each admitted chunk's task and run and refuses
the entire cancellation if an unfinished chunk is running, leased, or has
ambiguous active runs. Terminal task/run statuses must agree. Only unclaimed
queued work can be cancelled; the owner and admission fence commit in the same
transaction. Existing explicit lease-revocation callers keep their current
behavior through the separate `cancel` entry point.

This does not acknowledge termination of running workers. The workflow still
needs to select this path and handle active-worker cancellation separately.

Validation: PostgreSQL tests passed for both cancellation modes. The new mode
rejects a leased queued chunk, a running chunk, and a completed task with a
running run; rolls back earlier changes on those failures or authorization
revocation; preserves completed chunks; and safely replays cancellation.
Strict Clippy passed for all targets.

### Atomic cancellation of attached owners

The workflow owner-cancellation adapter now uses the stored owner/attempt and
saved PR identity to cancel unclaimed review work and append Cancelled in one
PostgreSQL transaction. It independently authorizes the owner workspace and
checks the workspace of every affected task. A claimed run rejects the whole
operation. Replay after the workflow leaves cancellation performs no mutation.

The standalone owner cancellation entry points retain their transaction
boundaries through a shared internal transaction helper. Scheduler selection
of the owner-specific adapters and running-worker termination remain open.

Validation: the PostgreSQL workflow test passed for rejection of a running
chunk, late authorization rollback of both owner cancellation and workflow
history, successful queued cancellation, and replay without another event.
Standalone strict and legacy cancellation tests also passed after the shared
transaction refactor. Strict Clippy passed for all targets.

### Cancellation after a shared review finishes

An attached workflow can now finish cancellation when its shared review owner
has already completed or failed, provided every admitted chunk and run is
terminal with matching statuses. This path preserves the owner's status,
result and metadata, as well as completed child work. A running or queued
child beneath a terminal owner rejects cancellation instead of hiding the
inconsistent state. Authorization still runs before the workflow transition
commits, and replay adds no event.

Validation: the PostgreSQL workflow fixture passed for the completed-owner
race, rejection of active and queued children, late authorization rollback,
result preservation and replay. The ordinary queued-owner cancellation fixture
also passed. Strict Clippy passed for all targets. This adapter still awaits
scheduler integration; active worker termination is separate unfinished work.

### Shared reviews in the native workflow scheduler

The issue worker now derives shared-review routing from the same tenant and
repository entries in `review_repositories` and `review_owners` that drive the
owner worker. Repository entries cover every PR; explicit owner entries cover
only their PR number. Ambiguous matching entries reject dispatch. Without a
matching entry, the workflow continues to admit a direct review.

For selected PRs, review dispatch attaches the existing owner. A missing owner
is deferred while the independent owner worker creates it. Once attached, the
scheduler uses the persisted association to observe its decision, consume its
publication receipt, and cancel unclaimed work. Resumption does not depend on
retaining the original admission configuration. Both workspaces are authorized
against the same pinned service identity on every operation.

Owner fix/recovery dispatch and running-worker cancellation remain unfinished;
this connects review admission, observation, publication and safe cancellation,
not the complete owner recovery cycle.

Validation: PostgreSQL scheduler tests passed with a separate review workspace
for approved and blocked decisions, queued-owner cancellation, completed-owner
cancellation, authorization rejection, and resumption without admission routing.
The approved path reached Done through final status/comment delivery. The direct
review regression and routing ambiguity unit test passed. Strict Clippy passed
for all targets. Blocked-owner validation stops at fix dispatch; it does not
claim that recovery execution is implemented.

### Native writer discovery for review recovery

Review-target resolution now records the confirmed PR number and URL on the
completed code/fix task as `forgejo_published_pr`, in the same transaction as
the durable review target. The existing recovery and merge discovery paths
can therefore find native issue writers. This is an output checkpoint; the
task's original input head remains unchanged.

Saved-target replay repairs a missing projection without another provider
request. A conflicting PR number rejects the operation. Existing publication
flags, including merge completion, are preserved, and authorization failure
rolls back a new projection. Recovery still independently verifies the source
workspace, native request, current PR/head and writer ownership before admission.

Validation: the PostgreSQL fixture passed for both existing and newly-created
PRs, projection repair, late authorization rollback, conflicting identity
rejection, and publication-flag/input-head preservation. Its blocked-owner case
also loaded the native source through the real recovery context reader. Strict
Clippy passed after removing a redundant unit expression. Full workflow
attachment to recovery and the subsequent review remain unfinished.

### Attach native fix dispatch to shared-owner recovery

When a shared owner requests changes or reports a blocker, the workflow
scheduler now looks for that owner's already-admitted recovery task. It uses
the saved owner attempt and admission key, validates the PR/head, native
request, issue, task/run tenant, writer workspace, and saved admission payload,
then appends the workflow's fix-dispatch event. It does not create another
writer or mutate the shared recovery task. Missing admission leaves dispatch
waiting for the independent recovery worker.

Owner-workspace and workflow-workspace authorization remain independent.
A later owner attempt does not change which admission this workflow selects.
This connects fix dispatch; observing recovery outcomes, attaching the next
review, and cancelling active recovery still require completion.

Validation: PostgreSQL workflow cases passed for BLOCKED and CHANGES_REQUESTED
owners in a separate review workspace. They cover waiting for admission,
wrong writer workspace, wrong run tenant, mismatched native request, late
authorization rollback, successful scheduler attachment and replay without
changing task records. The direct-review fix-cycle regression also passed.
Strict Clippy passed for all targets.

### Observe shared-owner recovery completion

The native scheduler now observes attached recovery tasks during the fix wait
stage. It reuses the attachment checks for owner attempt, source request,
workspace and admission payload, then requires matching terminal task/run
states and a reconciled recovery outcome. Active or ambiguously active runs
prevent advancement. A completed task without a receipt remains waiting.

A verified new-head or validation outcome completes the fix stage. A completed
task with a needs-input/no-progress outcome fails the workflow fix stage;
failed and cancelled tasks retain their terminal status. Outcome metadata must
match its durable receipt. The workflow event and final authorization check
share one transaction. This does not yet connect the subsequent review or
terminal publication for recovery tasks.

Validation: PostgreSQL scheduler cases passed for verified new-head progress,
validation-only progress and no-progress failure, using receipts produced by
the native recovery recorder. They also cover waiting for a receipt, task/run
status mismatch, altered outcome metadata, late authorization rollback and
idempotent observation. The direct-fix regression passed. Strict Clippy passed
for all targets.

### Finalize a workflow whose active task is shared recovery

Terminal status and completion-comment delivery now recognize the workflow's
attached recovery task. They verify the saved owner association, canonical
owner, admission/task/run binding, original native request, PR/head and writer
workspace, plus the workflow's recorded recovery-dispatch event. Native
workflow provenance is checked on the original code/fix parent rather than
requiring workflow-specific metadata on the shared recovery task.

The external terminal status still identifies the recovery task. Neither the
recovery task nor its shared owner is changed, and a newer owner attempt does
not invalidate this workflow's recorded recovery. The existing durable status
and comment receipts continue to gate the Finalized event.

Validation: the PostgreSQL no-progress recovery case published failed status
with the recovery task ID, delivered its completion comment, and entered
AwaitRetry. It rejected changed workspace/native-request bindings and preserved
all task records despite a newer owner attempt. Existing approved-owner and
direct triage finalization regressions passed, including their delivery/replay
checks. Strict Clippy passed for all targets.

### Cancel unclaimed recovery work from the native workflow

The recovery adapter now supports workflow cancellation. It locks the admitted
task and run, rejects ambiguous active runs, and only cancels queued work whose
lease owner and expiry are both absent. Leased or running work stays pending
cancellation. The task/run updates, decision-audit settlement and Cancelled
workflow event share one transaction and final authorization check.

Already-terminal task/run pairs can complete workflow cancellation without
changing their results. A cancelled workflow does not mutate its shared review
owner. Active-worker termination remains a separate, unfinished requirement.

Validation: the PostgreSQL scheduler cancellation case passed for leased and
running no-ops, late authorization rollback of task/run/workflow changes,
queued cancellation and replay. Recovery completion and direct-fix timeout
regressions passed. Strict Clippy passed for all targets.

### Pausing does not block recovery cancellation

Recovery pause checks now apply only to new workflow attachment. Observation,
attachment replay and cancellation retain all identity, workspace and admission
checks, but do not require automation to be unpaused. This prevents the pause
switch from trapping already-admitted work in the cancellation phase.

Validation: the PostgreSQL recovery-cancellation fixture passed with the final
cancellation executed by a subprocess whose real environment pauses both the
source issue and PR. It reached cancelled finalization and replayed without a
second event. The same fixture exercises leased/running no-ops and late
authorization rollback before cancellation. Strict Clippy passed for all targets.

### Attach the review after verified recovery

Review dispatch now recognizes recovery parents before the ordinary code/fix
path. It validates the original owner association, recovery admission,
completed run, successful workflow event and durable outcome. A new-head
outcome selects its canonical reviewer; validation-only progress requires the
next attempt of the same reviewer, never the prior decision.

After separate review-workspace authorization and a fresh exact-head PR check,
the next target, owner association and dispatch event commit together. Neither
a new writer nor another reviewer is created. Admission configuration changes
do not replace the recorded review workspace. Normal code/fix parents retain
their existing path.

This connects recovery to the next review wait. Finalization and repeated
recovery through that longer parent chain still require integration.

Validation: PostgreSQL scheduler cases passed for both new-head and
validation-only recovery. They reject the prior validation attempt, a running
recovery run, changed remote heads and revoked authorization; verify atomic
rollback, replay and the subsequent review wait. The direct-fix cycle regression
also passed. Strict Clippy passed for all targets. These tests stop at the next
review wait and do not prove finalization of the longer recovery chain.

### Finalization after recovery and re-review

Finalization now follows recovery parents back to the native workflow source.
Each hop must match the owner association, PR snapshot, recovery admission,
task/run binding and dispatch event for that fix round. The traversal is
bounded by the workflow's fix-round count; missing, ambiguous or cyclic
provenance cannot bypass source validation. Finalization still publishes the
active reviewer task ID and does not rewrite shared task metadata.

Validation: PostgreSQL scheduler workflows now reach Done after both new-head
and validation-only recovery, re-review approval, terminal status publication
and completion-comment delivery. A changed recovery/native-request binding is
rejected, and finalization preserves all task records. Failed-recovery and
no-recovery owner finalization regressions passed. Strict Clippy passed for all
targets. Multiple recovery rounds still need explicit end-to-end validation.

### Author-directed remediation contract

The cutover audit identified a separate Python entry point for author-directed
`review-remediation`. The issue workflow journal currently initializes only
ordinary issue/PR work; the presence of a Remediate state alone does not provide
this endpoint or its admission path.

`forgejo::remediation::Request` now validates the request in std-only Rust:
repository, Git object ID, bounded author/session routing, provenance ID,
signer, prompt, stable unique finding IDs and exact finding counts. Git SHA-1
and SHA-256 IDs are accepted and normalized. Unknown fields and control-bearing
signers are rejected. Finding IDs have a 128-byte bound. Metadata extraction
returns claims only, without setting `provenance_verified` or accepting a
caller-selected destination.

This is not yet an HTTP handler. Trusted author/session verification, durable
remote-task creation with remediation metadata, journal admission, execution
and endpoint cutover remain necessary before deleting the Python endpoint.

Validation: four Rust unit tests cover valid requests, claimed-versus-verified
metadata, unsafe routing, injected authority fields, checklist mismatch and
duplicates, prompt bounds and both Git object ID lengths.
Strict Clippy passed for all targets.

### Native remediation creation transport

The native remediation contract now emits the first-party Forgejo creation
payload, including the exact PR/head, head-derived idempotency key, author
session claims and finding checklist. `task_creation::Client` can send it to
its configured repository only. It requires the caller's authorization before
I/O, does not retry automatically, and reports uncertain responses as unknown.
The payload omits `provenance_verified`; a syntactically valid claim is not a
verification result.

The Python route audit found only optional shared ingest-token checking before
setting the verified flag. There is no independent author/session check in
that endpoint to port. Native trusted verification and durable admission are
still required before enabling this transport in the HTTP route.

Creation now checks the encoded JSON size against the local HTTP transport's
1 MiB limit before authorization or I/O, including escape expansion. Larger
payloads fail locally rather than being reported as an uncertain remote write.
This transport limit can be stricter than the remediation parser's character
limit and remains a cutover compatibility consideration.

Validation: all six Forgejo creation transport tests passed, including exact
remediation payload replay after an uncertain response, destination mismatch,
authorization denial, malformed receipts and encoded-size preflight. Strict
Clippy passed for all targets.

### Durable remediation intake

Migration 163 adds a tenant-scoped inbox for author-directed remediation.
The native runtime checks its service identity and workspace grants, and stores
the normalized request before any remote task creation. The repository/head
key admits exact retries and rejects changed prompts, sessions, PRs, workspace
bindings or models. Admission rechecks authorization before commit and honors
repository/PR pauses. Requests exceeding the creation transport's encoded size
limit are rejected before storage.

Inbox records remain `pending_verification`: admission neither dispatches work
nor upgrades caller-provided author/session claims into verified provenance.
Trusted verification, remote creation coordination and HTTP routing are still
required before the Python remediation endpoint can be removed.

Validation: the PostgreSQL integration test passed with all bundled migrations.
It covers initial and late authorization failure, rollback, exact retry,
conflicting prompt/session/PR/model, foreign workspace rejection, separate
admission in another tenant, and no task creation or verified-provenance flag.

### Existing agent provenance verification

The current agent implements an HMAC-SHA-256 provenance trailer protocol in
`codetether-agent/crates/codetether-provenance/src/signature.rs`. The native API
now verifies that exact 13-field, newline-delimited payload without additional
Rust dependencies. Its test uses the independently fixed signature from the
agent's `signature_tests.rs`.

Verification binds the request's agent, session and provenance ID to an
operator-owned key and tenant. It rejects duplicate or empty recognized
trailers, missing required fields, and changes to optional signed fields.
The key must come from trusted configuration, never the request. This proof
alone does not bind a PR head, Forgejo login, commit signer or review findings;
those still require independent Forgejo verification before execution.

Validation: all three native provenance verification tests passed; strict
Clippy passed for all targets. Forgejo commit retrieval and verified admission
are not wired by this change.

### Independent Forgejo remediation evidence

The native verification client reads the configured repository's PR, then its
exact head commit through `/git/commits/{sha}` with verification enabled, then
reads the PR again. Both PR observations must be open, unmerged, have the
requested number/head, and identify the requested author. The commit must have
the exact head SHA and a verified signature whose signer username matches that
author. The accepted `git_signer` is the existing `forgejo:{login}` form.
The commit message must also pass the existing agent provenance HMAC check.

Transport uses the operator's loopback gateway and token; it follows no URL from
the request or provider response. Authorization is rechecked before and after
each read. Successful evidence binds the exact request, tenant, key ID, gateway
and signer without retaining the signing secret. This is a point-in-time
observation; durable admission and dispatch must still handle revocation and
head changes. Conversation binding and review-finding validation also remain
separate from this author proof.

The endpoint and response fields were checked against the local Forgejo 15.0.5
source (`routers/api/v1/repo/commits.go`, `modules/structs/repo_commit.go`,
`modules/structs/hook.go`, and `modules/structs/pull.go`). Forgejo's official
[API documentation](https://forgejo.codeberg.page/docs/v17.0/user/api/) identifies
its instance Swagger document as the version-specific API reference.

Validation: three transport tests pass, covering successful verification,
wrong/changed heads, closed or merged PRs, author and signer mismatches,
unverified commits, altered HMACs, provider errors, destination mismatch, and
authorization denial before and after a read. No live remediation was sent.

Migration 164 stores successful author evidence and its observation time on the
accepted inbox row. The database operation locks the exact accepted request,
rejects changed workspace/worker/model bindings, fetches new evidence with the
current key, then rechecks authorization before commit. The runtime pins the
service identity throughout this operation. `author_verified` records remain
historical evidence, not permission to execute; a failed re-verification does
not refresh their timestamp. No task or remote creation is performed.

The PostgreSQL tests cover rollback after final authorization denial, required
prior intake, immutable routing bindings, successful evidence persistence,
current-key rejection after rotation, unchanged historical evidence on failure,
and no task creation. Concurrent tests exposed a timestamp-only temporary
folder collision; the shared fixture now adds a process-local atomic sequence.

After fixing the fixture collision, both remediation PostgreSQL integration
tests passed concurrently with all bundled migrations. Strict Clippy passed
for all targets.

### Current producer conversation continuity

The active producer at
`/home/riley/spotlessbinco/scripts/codetether-review/author_delivery.sh` uses
`forgejo_pr_{number}_{first20hex}` where the digest is Git's SHA-1 blob hash of
`{repository}#{number}`. Its checkout uses SHA-1 object format. This differs
from older unintegrated design patches under the agent's evidence directory;
those patches are not the current wire contract.

Rust now derives the current producer's identifier directly, using the existing
SHA-1 implementation for identifier compatibility only. Author verification
rejects a different `context_id` before network I/O. The conversation remains
stable across head and author changes, as in the producer; signed session
provenance separately proves author/session ownership. This identifier alone
is not an authorization credential. Intake still accepts unverified claims,
but an incorrect conversation cannot pass verification.

The compatibility unit test uses a vector independently computed with
`printf 'owner/repo#7' | git hash-object --stdin`. It checks repository/PR binding
and stability across head/author changes. The transport test checks rejection
of an unbound conversation before authorization or network access.

Validation: eight remediation/provenance unit tests, three verification
transport tests, and the PostgreSQL author-evidence integration test passed.
Strict Clippy passed for all targets. Findings remain structurally validated
request data (unique IDs and exact counts), not claims authenticated by the
author signature; task creation and endpoint integration are still pending.

### Durable remediation task creation

Migration 165 adds the remote creation ledger for accepted remediation requests.
The native runtime pins the service identity and checks workspace authorization.
Creation checks the exact stored request and routing, verifies fresh author
and conversation evidence, and commits the payload, gateway and idempotency
key before attempting a POST. A second transaction rechecks the binding and
fresh evidence while holding the request/receipt locks, then sends the existing
Forgejo `review-remediation` payload.

Unknown responses retain the same pending payload and key. Authorization loss
after a successful POST is also an unknown outcome; the local receipt remains
unconfirmed. A confirmed receipt is returned on subsequent authorized calls
without requiring an obsolete PR head to remain current. Changed requests,
models or destinations are rejected. Pending retries still require a current
matching PR head and valid signing key. The ledger has a destination/repository/
key uniqueness constraint so tenants cannot independently create the same
remote idempotency key.

Author verification now has an internal transaction-taking helper shared with
creation, preserving its existing standalone operation. No local execution
work is admitted yet: native remediation workflow dispatch and HTTP routing
remain to be connected. This stage does not remove the Python endpoint.

Validation: both remediation PostgreSQL integration tests passed with all
bundled migrations. The creation test observes committed payload state from a
separate database connection before each POST, checks identical bytes across
503/201/201 responses, forces authorization loss after the second POST, then
confirms successful receipt replay without network access. It also checks
changed prompt/model/gateway rejection and that no local task was created.
Strict Clippy passed for all targets.

### Native remediation workflow admission

Migration 166 extends the existing workflow journal with an explicit remediation
source. Conditional foreign keys preserve the original issue-creation binding
and add a remediation-creation binding; both sources use the same ordered event
history and replay engine. Remediation starts at the existing `Remediate` stage.
Reading a remediation through the issue entry point is rejected.

Native admission requires a confirmed remote creation receipt, exact request
and gateway binding, current author/session evidence and workspace authorization.
It checks workspace writer conflicts, cleanup state and budget before creating
one build task and queued run. The task retains the author session, conversation,
finding checklist and workspace-preservation metadata, with priority 500 and
a seven-day timeout matching the Python dispatch contract. Verified provenance
is set only after the fresh proof check.

Task, run, author evidence and the Dispatched event commit together. Replays
return the existing task/run without duplicating execution. The runtime pins
the service identity through admission. Observation, finalization, scheduler
integration and HTTP routing remain unfinished, so the Python remediation path
has not yet been removed.

Validation: both remediation PostgreSQL tests and the existing issue workflow
integration test passed with all bundled migrations. The remediation test
checks confirmed creation before journal initialization, source separation,
late-authorization rollback of tasks and events, a single queued run on replay,
and preserved session/conversation/priority/timeout metadata. Strict Clippy
passed for all targets.

### Remediation outcome observation and queued cancellation

The shared direct-stage observer now handles remediation. It verifies the
admitted task/run identities, tenant/workspace, remote task, workflow attempt,
model, target worker and saved author/session/checklist metadata. Completed or
failed task records advance the workflow only when the exact run agrees and
no other queued/running/input-waiting run remains. The observer preserves the
task result and moves the workflow into its existing finalization phase.

The same path supports cancellation after a workflow cancel request. It can
cancel the exact unclaimed queued run atomically with the workflow event and
audit settlement, or acknowledge a consistently terminal task/run. Claimed
or running work remains pending; it does not infer process termination from
lease expiry. Runtime entry points pin and recheck the service identity.

Finalization delivery, timers, scheduler integration and HTTP routing remain
unfinished for remediation. The Python path is still retained until those
parts are connected and verified.

Validation: the PostgreSQL integration passed in completed, failed and queued
cancellation modes. It covers altered session metadata, task/run disagreement,
an extra active run, authorization rollback, idempotent observation, preserved
terminal records, and refusal to cancel leased or running work. The existing
issue workflow integration also passed after the shared-observer changes.
Strict Clippy passed for all targets.

### Shared durable remediation deadlines

The existing issue workflow timer now also handles remediation through the
same implementation. Stage expiry is measured from the current task's saved
Dispatched event; retry expiry is measured from the latest Finalized event.
Both retain the seven-day interval and use PostgreSQL's clock, so process
restarts and polling do not reset deadlines. Expired stages request
cancellation, preserving the requirement for unclaimed or terminal work before
cancellation can complete. Retry expiry ends an already-finalized failed or
cancelled attempt's retry window.

Runtime timer entry points pin the service identity and repeat workspace
authorization before the event commits. Remediation scheduler and finalization
publication are still unfinished. The retry timer test explicitly simulates
the finalizer's confirmed-delivery event; it does not claim publication has
been implemented.

Validation: remediation stage-timeout and retry-window PostgreSQL modes passed,
including early polling, expiry, authorization rollback and replay. The stage
test also confirms that timeout leaves leased/running work awaiting cancellation
and only cancels it once unclaimed. Existing issue stage-timeout and queued-cancel/
retry-expiry regression modes passed after consolidating the timer implementation.
Strict Clippy passed for all targets.

### Remediation finalization through shared delivery receipts

Remediation now uses the existing terminal-status and completion-comment
publishers and receipt tables. The new source projection validates the
confirmed creation destination, active task/run binding, saved author/session
claims, workflow attempt and terminal run state. It rejects altered provenance
or active competing runs and preserves task results and session metadata.

Status intent is committed before its first write. An uncertain write is
reconciled by reading the same remote task rather than repeating the PATCH.
The completion comment is similarly persisted before POST and reconciled by
its existing workflow marker and exact body. Only a confirmed status and
comment permit the Finalized event. Successful remediation then becomes Done;
failed, cancelled and timed-out attempts enter the existing retry window.
The runtime wrapper rechecks the pinned service identity and safely returns
an already-advanced workflow without re-publishing.

Scheduler integration and HTTP routing remain unfinished. The remediation
retry-timer integration fixture now uses actual finalization delivery rather
than manually inserting the finalization event.

Validation: PostgreSQL integration modes passed for completed, failed with retry
expiry, cancelled and timed-out remediation, plus existing issue finalization.
They exercise lost status/comment responses, read-only reconciliation without
repeated writes, exact completion text, destination mismatch, altered provenance,
unchanged worker records and confirmed workflow transitions. Strict Clippy
passed for all targets.

### Background remediation scheduler

The existing Forgejo worker now accepts explicit `remediation_repositories`
enrollments. Each binds a tenant, workspace, repository, author worker, model
and file-backed provenance key. Duplicate repository/worker routes, unbounded
configuration and relative secret paths are rejected. Service and Forgejo
credentials and the provenance secret are reloaded each cycle; the service
principal remains pinned. The provenance file is read as exact UTF-8 bytes,
without trimming or logging its contents.

The scheduler scans at most 32 accepted requests per call, with a head cursor
for fair continuation after failures. Each request advances one lifecycle step:
remote creation, native run admission, observation/timeout, queued cancellation,
finalization, or retry expiry. Every operation rechecks the accepted binding
and workspace authorization. Completed workflows do not dispatch again. The
worker stops on identity/authorization rejection and reports other deferrals
without logging request prompts or secrets.

The public remediation HTTP route remains to be connected. The scheduler
consumes the durable inbox already implemented; configuration alone does not
create a request.

Validation: all eight Forgejo configuration tests passed. The PostgreSQL
remediation lifecycle fixture passed in completed, failed/retry-expiry,
queued-cancellation and stage-timeout modes, driving successful transitions
through the scheduler. Its pagination checks process 35 rejected requests over
two batches without losing the completed workflow behind them.
Strict Clippy checks passed for all Rust targets.

### Native remediation controls

The signed Forgejo control route now includes explicitly enrolled remediation
repositories that also match the webhook routing configuration. Cancel and
retry use the existing signed control protocol, journal and deduplication ledger.
Remote task IDs resolve against both issue and remediation creation receipts,
with exact tenant, repository, workspace, worker and model matching. Multiple
matching workflows are rejected; identical routing entries are collapsed.
Remediation retries return to author-session admission, which still requires
fresh author proof before execution.

Validation: the signed HTTP routing test passed for both issue and remediation
enrollments. PostgreSQL tests passed for existing issue controls and remediation
cancel/retry, including late authorization rollback, wrong-worker rejection,
idempotent replay, changed-command rejection and a second remediation attempt.
Strict Clippy checks passed for all targets.

### Native remediation HTTP intake

`POST /v1/agent/forgejo/review-remediations` now authenticates the caller, selects
an enrolled tenant/repository/target-agent route, and pins that principal through
workspace authorization, durable acceptance, remote creation and journal
initialization. It reads Forgejo and provenance credentials only from operator
configuration. Claimed provenance is independently checked before creation and
again at admission. Uncertain outcomes preserve the same request for recovery.
The response preserves the producer's task and workflow identifier fields; the
workflow identifier now refers to native orchestration rather than Temporal.
The native identity verifier and OPA grants replace optional legacy ingest tokens.

The superseded Python remediation intake module, monitor endpoint and Python
intake/activity fixture have been removed. Native request-validation tests,
HTTP routing tests and the PostgreSQL lifecycle fixture cover their replacement,
including priority, timeout, author-session continuity and checklist metadata.
The shared legacy Temporal modules remain until their other workflows migrate.

Validation passed: two HTTP adapter tests, a live-server unauthenticated-request
test, and the PostgreSQL lifecycle test using the combined submission path,
including identical replay after uncertain creation. The edited Python monitor
module parses, and no Python imports or references to the removed intake remain.
Strict Clippy checks passed for all targets.

### Retired Temporal author remediation

Removed the Python author-remediation workflow branch and its direct-dispatch
metadata copying, priority override and progress-reporting branches. The native
Rust intake, journal, scheduler and signed controls now own this operation.
The legacy client rejects attempts to start it before connecting to Temporal;
stale workflow inputs and direct activity calls fail without dispatching work.
Other Python issue/review workflows remain pending their migration.

Validation: 25 stage/idempotency and legacy replay tests passed; all eight
remaining workflow tests passed. The additional client rejection test passed
and proves no Temporal connection is attempted. The initial test collection
needed a DATABASE_URL, so these mocked tests used an unreachable synthetic URL.

### Running-worker cancellation audit

The native scheduler currently cancels an unclaimed queued run directly. For a
claimed run it waits for matching terminal task/run records. The existing worker
completion implementation (`execution_finish`) accepts a cancelled result only
from the registered owning worker with the current live run lease; an expired
lease or a different worker cannot acknowledge it.

The separate agent repository's current extended-heartbeat client
(`crates/codetether-a2a-http/src/worker/heartbeat_response.rs` and
`worker/heartbeat_loop/lease.rs`) logs failed renewals and does not use them as a
termination signal. Therefore refusing renewal is not a cancellation-delivery
mechanism. Remaining work is explicit cancellation delivery and execution-stop
acknowledgment, including a fenced path for acknowledgments after lease/deadline
expiry. Keep the workflow waiting until termination is established.

Validation: the PostgreSQL remediation lifecycle fixture passed with
`FORGEJO_REMEDIATION_CANCEL=1 FORGEJO_REMEDIATION_WORKER_CANCEL=1`. It rejects an
expired lease and a different worker, retains the cancelling journal state,
then accepts an owning-worker completion and proceeds through finalization and
signed retry. Duplicate completion is rejected. Strict Clippy passed all targets.

### Durable cancellation intent

Migration 167 adds cancellation requests bound to tenant, task, run, worker and
resume attempt. A cancelling native Forgejo workflow persists an idempotent
request for a claimed running task, rechecks authorization before commit, and
continues waiting. It does not overwrite the task or run status. Unacknowledged
requests block execution claim/resume, including after lease expiry.

A matching worker terminal completion acknowledges the request in the same
transaction. Cancellation suppresses automatic transient retries and post-clone
follow-up creation. Existing lease ownership checks still apply to completion.
Worker polling/delivery and a fenced late-acknowledgment endpoint remain to be
implemented; this change establishes their durable backing state.

Validation: PostgreSQL tests passed for running-worker cancellation, cancellation
settled by a normally retryable worker failure, and the existing signed issue
control flow. They check authorization rollback, request deduplication, blocked
resume, terminal acknowledgment and finalization without requeueing.
Strict Clippy checks passed for all targets.

### Cancellation discovery and late acknowledgments

Worker run discovery and successful lease-renewal responses now expose the
matching cancellation request. The new authenticated acknowledgment endpoint
reuses terminal completion with an exact request ID and resume-generation
check. Only that explicit path may settle a cancellation after lease/deadline
expiry; normal completion retains its live-lease requirement. The transaction
also requires the current task/run owner and rejects any other active run.
Completion publication and loop feedback remain after commit.

See [worker cancellation](worker-cancellation.md) for the wire contract and
rollout boundary. Consuming the field and stopping execution in the separate
agent is still pending.

Validation: all seven application-server tests and the acknowledgment parser test
passed. The PostgreSQL late-cancellation fixture verifies discovery after
expiry, heartbeat delivery, foreign-worker filtering, wrong request IDs, stale
resume attempts, publication after acknowledgment, and no repeat publication
on a duplicate HTTP acknowledgment. Strict Clippy passed all targets.
The ordinary live-lease transient-failure cancellation regression also passed.

### Agent cancellation transport

The separate agent repository now has cancellation client helpers in commit
`b62860ce7`. They validate discovered requests against the caller's task, run and
resume attempt, preserve the exact cancellation ID, and send the acknowledgment
through existing credentials and proof signing. Conflict responses remain errors;
server error bodies are excluded from diagnostics. No dependencies were added.

Three focused client tests and two Rustdoc examples passed. The lifecycle still
needs to consume discovery, stop the matching execution and children, drain
accepted output, and then call the helper. The agent's existing output-drain
barrier and session control are the integration points. Its unrelated working
changes and the parent repository's existing submodule pointer change were not
included in this commit.

### Failed Forgejo status migration

The remaining Python webhook still handles failed commit-status events through
`_handle_status_event` and `create_status_remediation_task`. Native review and
mention intake does not yet replace that path. The new native `status_event`
parser verifies the existing Forgejo/Gitea HMAC contract before extracting
bounded repository, head, status context and diagnostic fields. It accepts the
legacy failure/error/warning states, filters configured bot senders, and ignores
CodeTether review contexts, including the current spaced Harvester context.
Payload repository credentials and URLs never become routing configuration.

This parser is not mounted as an acknowledgment-only handler. Durable intake,
explicit remediation opt-in, independently verified current PR resolution,
authorized admission and scheduler execution remain necessary before removing
the Python status path. Existing native review and mention routing is unchanged.

Validation: three focused Rust status-event tests passed, covering exact-byte
signature tampering, header ambiguity, duplicate keys, invalid repository/head,
state handling, self-event filtering, bounded projection and digest changes.
Strict Clippy passed for all targets. No third-party dependency was added.

### Durable failed-status intent

Migration 168 adds a native `forgejo_status_inbox`, separate from the old Python
webhook queue. Acceptance requires a trusted enable flag, a matching configured
repository and a tenant-owned workspace. Service/workspace authorization runs
before the insert and again before commit. The receipt is keyed by tenant,
repository and exact signed-body digest; replay cannot replace its workspace,
worker, model or projected intent. Concurrent identical deliveries share one
receipt. Only head, context, state and diagnostic fields are retained; incoming
repository credentials are discarded.

Receipts remain `pending_resolution`. They do not create tasks or runs and do
not grant execution authority. Changed status bodies may produce distinct
receipts; later remediation admission must independently deduplicate work by
repository, PR, head and status context. The HTTP route and scheduler now use this inbox; see the status webhook
cutover below for enrollment and execution boundaries.

Validation: the PostgreSQL integration test passed after applying all bundled
migrations. It covers disabled intake, repository mismatch, foreign workspace,
late authorization rollback, replay authorization, immutable worker/model,
concurrent duplicate delivery, credential exclusion, and no task/run/legacy
queue side effects. Strict Clippy passed for all targets.

### Resolve status remediation to a current PR

The native status-target client uses a configured loopback gateway and explicit
repository/token. It searches up to twenty pages of fifty open PRs, rejects
repeated records and multiple PRs matching the signed head, and never returns a
candidate from an incomplete search. After completing discovery it fetches the
selected PR again and requires the same PR number and head, an open/unmerged
state, a bounded branch, and no explicit mergeability failure. Authorization
runs before and after every network read. Remote URLs are diagnostic data and
are never followed.

The result is a current snapshot, not execution authority. Persisted status receipts now feed resolution, deduplicated admission and
scheduler execution as described below.

Validation: six local HTTP tests passed for later-page discovery, fixed paths
and explicit token delivery, repeated/full-page limits, multiple matches,
changed/closed/unmergeable PRs, repository mismatch and authorization revocation.
Strict Clippy passed for all targets. No dependencies were added.

### Resolve persisted status receipts after restart

Migration 169 stores a receipt's resolved PR number, head and branch separately
from its immutable signed intent. Resolution now accepts an authorized stored
head without reconstructing a signed webhook object. It reloads the receipt and
tenant workspace before and after remote reads, rechecks the configured routing,
and rejects receipt changes. After network discovery it locks and checks the
receipt again, honors the repository/PR pause, reauthorizes, and commits the
resolution. No database lock is held during the remote request.

An identical target is replayable; a different PR/head/branch cannot replace an
existing resolution. No-match results leave the receipt pending. A stored target
is still only a snapshot: task admission must revalidate current remote state.
HTTP enrollment, worker polling and task admission are connected below; the
superseded Python status handler has been removed.

Validation: PostgreSQL integration passed for resolution from a stored receipt,
disabled/rerouted rejection before network access, late authorization rollback,
identical replay and conflicting replacement refusal. Seven resolver tests and
strict all-target Clippy checks passed. No dependencies were added.

### Admit native status preparation and continuation

Migration 170 records one preparation admission per tenant, repository, PR,
head and status context. Native admission re-resolves the stored status target,
then uses the configured checkout client to verify the repository clone URL,
open PR, same-repository head/base, pinned head and branch. The preparation
plan uses the existing `clone_repo` → `post_clone_task` contract; the child is a
build task targeting the same configured workspace, worker and model. CI text
is carried as untrusted diagnostic data, not execution configuration.

A tenant lock serializes duplicate and busy-workspace checks. New admissions
apply cleanup and budget checks and commit the preparation task, queued run and
logical duplicate key together. Both stages retain priority 500; preparation
has the existing seven-day timeout. A changed status description with the same
logical key reuses the original task rather than overwriting its prompt.
Authorization is rechecked before commit. Native webhook enrollment and polling are connected below. Execution by a
deployed worker remains cutover validation work.

Validation: PostgreSQL integration passed for late authorization rollback of all
execution records, exact replay and changed-description deduplication, pinned
clone/build metadata, and the real native claim/completion database path.
Completing preparation admitted exactly one build continuation; duplicate
completion failed; the continuation was then claimed and completed. Strict
all-target Clippy checks passed. No dependencies were added.

### Enrolled status worker and service authorization

`CODETETHER_FORGEJO_PUBLICATION_FILE` now accepts an optional
`status_repositories` list. Each entry requires exactly `tenant_id`,
`workspace_id`, `repository`, `worker`, `model`, and an authorized HTTPS
`clone_url`. Duplicate repositories, global/pending workspaces and mismatched
clone paths are rejected. Status entries count toward the existing global
128-job limit. Issue and review enrollment do not enable status repairs.

The owned Forgejo worker now polls these entries with bounded digest cursors.
It pins each tenant's service subject at startup, reloads credentials and checks
the subject before each tick, and stops on authorization loss. Runtime entry
points reuse the same pinned-claims and workspace OPA checks as issue workflows.
Each tick scans at most 32 pending receipts, admits or reconciles their native
repair, and excludes already mapped logical repairs on later scans. Transient
failures remain deferred; no polling transaction holds locks during network I/O.

Webhook status intake now selects and matches this explicit enrollment.
Existing Python enable flags do not implicitly enroll native status repairs.

Validation: the configuration test passed for explicit opt-in, invalid clone
paths, unsafe workspaces, unknown fields and duplicate repositories. PostgreSQL
scheduler coverage passed through real native admission, then verified a second
tick made no provider request and created no duplicate work. Disabled intake and
authorization revocation were rejected. Strict all-target Clippy passed.

### Status webhook cutover to Rust

Signed `status` deliveries now enter the native `/v1/webhooks/forgejo` route.
Intake verifies the exact signed body before loading repair configuration, and
requires the repository in both `CODETETHER_FORGEJO_WEBHOOK_FILE` and
`CODETETHER_FORGEJO_PUBLICATION_FILE`. The publication file's
`status_repositories` entry must match the webhook tenant, workspace, worker
and model. Intake uses the publication service credential and current workspace
OPA authorization; incoming bearer headers do not select an identity.

Missing status enrollment returns `accepted: false` with
`status-remediation-disabled`. Invalid configuration fails closed. Successful
intake acknowledges only the committed receipt; the owned status worker then
resolves the current PR and admits its existing clone/build workflow. Operators
must explicitly enroll status repositories; the former Python
`FORGEJO_STATUS_REMEDIATION_ENABLED` switch does not enable native repairs.

The Python status dispatcher, task builder, status-only policy helpers and their
superseded tests have been removed. Its legacy HTTP branch returns 410 directing
deliveries to Rust, after verifying the signature. Other Python issue and review
helpers remain until their remaining callers are migrated.

Validation: the PostgreSQL/OPA HTTP fixture passed signed intake, duplicate
receipt replay, disabled enrollment, mismatched routing, authorization loss,
invalid configuration and tampered signatures. Intake created one receipt and
no task. Earlier native status scheduler and clone/build completion fixtures
cover the subsequent database lifecycle; deployed worker execution remains to
be validated during full application cutover.

The ten native status parser/resolver tests, nineteen remaining legacy Forgejo
webhook/automation tests, and strict all-target Rust Clippy checks also passed.

### All public Forgejo webhook intake now belongs to Rust

The remaining Python `/v1/webhooks/forgejo` endpoint now verifies the signature
and returns 410 for every event, directing delivery to the Rust API. It does
not parse task intent, acknowledge new work, insert a legacy receipt or call
Forgejo. Configure repository and instance hooks to use the native API's URL;
its endpoint path remains `/v1/webhooks/forgejo`. Issue, issue-comment, PR-comment,
review and failed-status intake use the native repository enrollment and durable
queues. This also applies to ping deliveries sent to the retired endpoint.

The unused Python fail-open claim/release implementation and its tests have
been removed. `scripts/verify_duplicate_delivery.sh` replaces the Python probe:
it runs the Rust PostgreSQL integration fixture against its own disposable
container, proving concurrent duplicate arbitration, independent comments,
immutable intent/routing and rejection on authorization loss. Docker and a
local `postgres:16-alpine` image are required. It does not use the application's
`DATABASE_URL` or prune application delivery history.

Legacy receipt draining and explicit legacy recovery are still Python and are
not removed in this step. Their persisted data, identity/schema helpers and
Temporal callers remain intact until that recovery path is migrated. The
native receipt table remains separate, so retired intake cannot accidentally
start a second legacy execution for a newly accepted native delivery.

Validation: the replacement duplicate-delivery probe passed with real native
PostgreSQL intake. All 33 focused legacy webhook, identity-key and automation
tests passed, including ten retired-intake cases that assert no receipt or
provider call. The shell probe passed `bash -n`.

### Native provider verification for legacy delivery recovery

`forgejo::legacy_recovery` reconstructs an old delivery's current intent using
only a configured Forgejo gateway, repository and token. It validates the
legacy repository/issue/event/key relationship before any network request,
checks for existing remote agent tasks, requires the current issue to be open,
and verifies the repository returned by Forgejo. Comment recovery additionally
requires the exact comment ID and full repository/issue path; matching only the
last issue-number segment is insufficient.

The reconstructed payload uses the same intent parser as signed webhook intake,
without manufacturing a signature. That parser remains private to the Forgejo
module; public webhook verification still authenticates the exact request bytes
first. Recovery filters bot aliases and nonactionable current text, projects
only canonical intent, and rechecks authorization before and after provider
reads and before returning eligibility. It does not follow provider URLs or
perform any POST, enqueue, task creation or database write.

This is the provider-verification stage, not a recovery command. Local legacy
row lookup, current-work checks, atomic native admission and CLI wiring still
need to be connected before the Python recovery command can be removed.

Validation: seven local HTTP recovery tests passed, covering immutable legacy
identity, exact provider paths and credentials, existing remote work, malformed
responses, bot/nonactionable text, closed or mismatched issues, comment binding,
and authorization revocation. Three existing signed issue-intent tests passed,
including tampered-body rejection. Strict all-target Rust Clippy passed. No
third-party dependency was added.

### Authorized native legacy-recovery dry run

`postgres::forgejo_legacy_recovery` now reads a legacy delivery in a read-only,
repeatable-read transaction. It authorizes the enrolled tenant workspace before
looking up the row and again before returning. Missing legacy tables are a
normal missing result; discovery does not create them. The record must match
the configured repository and canonical delivery identity. Paused requests,
existing local work, legacy inbox receipts and native issue receipts prevent
recovery; mismatched native routing fails closed.

Dry-run verification composes this snapshot with the native Forgejo reader.
Every provider boundary repeats the database and authorization checks and
compares the full original legacy row. Database transactions end before remote
I/O. A changed/deleted record or newly existing work invalidates the candidate;
local errors retain their classification. Runtime entry points pin the same
verified service subject and OPA workspace grants as ordinary issue intake.

This remains read-only. Atomic admission, explicit recovery command wiring and
removal of the Python recovery/drain implementation remain unfinished. No old
receipt, task or audit row is deleted by discovery or provider verification.

Validation: the PostgreSQL integration test passed missing-table discovery,
foreign-workspace and late-authorization rejection, immutable snapshot replay,
current provider verification, row changes during provider I/O, existing local
work, both inboxes, routing conflicts and malformed legacy identities. Discovery
created no tasks or receipts and retained the legacy audit row. Strict all-target
Rust Clippy passed. No third-party dependency was added.

### Atomic native admission of a recovered delivery

`forgejo_legacy_admission::recover` now combines provider verification with a
transactional native receipt insert. After verification it briefly takes bounded
write-excluding locks on the legacy audit table, both inboxes and tasks. These
cover older writers that do not participate in native tenant locking. A fresh
read-only snapshot under those locks must equal the original candidate, and the
workspace remains share-locked and authorized through commit. No Forgejo request
runs while these locks are held.

Recovery uses the same immutable insertion logic as signed issue intake. Late
authorization loss rolls back the receipt; an uncertain commit is reported as
unknown. A repeated invocation sees existing native work without contacting the
provider. Successful recovery preserves the legacy audit row and creates only a
native receipt, leaving task creation to the existing native issue worker.

The locks are deliberately broad for this explicit recovery operation, with
five-second lock and statement timeouts. This is not a periodic polling path.
The runtime wrapper pins service identity and uses the normal OPA workspace
authorization. The operator command and authenticated API are connected below; the Python
recovery command has been removed.

Validation: PostgreSQL integration passed late-authorization rollback, successful
single receipt admission, replay without provider access, retained audit history
and zero task creation. Competing writes to each of the four locked tables
received PostgreSQL lock-timeout errors before commit. The normal signed issue
intake integration passed unchanged duplicate/immutability checks. Strict
all-target Rust Clippy passed; no third-party dependency was added.

### Native recovery command and Python recovery removal

`codetether-forgejo-recover DELIVERY_KEY --token-file PATH` now calls the running
native API at `/v1/agent/forgejo/legacy-recovery`. It defaults to a read-only
provider/database verification; only `--enqueue` requests atomic admission.
`--address` selects a nonzero loopback API endpoint (default `127.0.0.1:8003`).
The command does not initialize background workers or load database credentials.
It reads a bounded token file, does not print the token and rejects duplicate
options and non-loopback destinations.

The API accepts only `delivery_key` and optional Boolean `enqueue`. It selects
operator-owned issue enrollment, pins the caller's verified subject and uses
normal tenant/workspace OPA checks at every recovery boundary. Tenant, workspace,
model, worker and provider destinations cannot be supplied in the request.
Responses contain only eligibility, queue status, reason and delivery key.

The Python `forgejo_inbox_recovery.py` command and obsolete recovery/context
parser tests are removed, along with the now-unused Python issue-context
parsers. Existing legacy inbox draining and its shared helpers still remain.
Operational commands and cutover boundaries are documented in
`docs/operations/forgejo-inbox.md`.

Validation: the PostgreSQL/OPA runtime fixture passed the new HTTP dry run,
explicit enqueue, replay, authorization failure, unknown-field rejection and
zero-task side-effect checks. Two executable CLI tests passed default mode,
explicit enqueue, credential transport and invalid/remote endpoint handling.
All 26 focused remaining Python webhook/automation tests passed. Strict
all-target Rust Clippy passed. No third-party dependency was introduced.

### Native handoff for never-attempted legacy inbox receipts

`forgejo::legacy_inbox` validates a persisted receipt against its configured
repository/API base and recomputes the legacy delivery identity from its
canonical issue/comment key. It projects intent through the shared native
parser. Only pending rows with zero attempts, no notification, no plan, no
result and no remote task ID qualify as never attempted. Every other unfinished
row requires reconciliation; acknowledged rows are already complete for intake.

Migration 171 adds `forgejo_legacy_transfers`, tying the preserved old receipt to
its native successor, enrolled routing and original-row digest. Native transfer
acquires the exact advisory lock used by the Python inbox worker, re-reads the
row under lock, authorizes the workspace, inserts/reconciles the native receipt,
and acknowledges the legacy receipt in one transaction. A lost or denied
commit cannot leave only one side of the handoff committed. Existing transfers
are replayable only with matching tenant/workspace/worker/model enrollment.

This operation performs no provider call and creates no task. Its runtime entry
point pins the caller and rechecks OPA workspace authority before commit.
Automatic draining and adoption/reconciliation of attempted receipts still need
to be connected; the Python inbox worker remains until those paths are ready.

The initial transfer path also requires the receipt to be isolated: any other
legacy receipt for the same repository/issue requires grouped reconciliation.
This prevents a legacy predecessor or follower from advancing independently
while native intake takes ownership. Public legacy intake and the old recovery
command no longer create new legacy receipts.

Validation: the PostgreSQL integration passed contention with the real legacy
advisory lock, late-authorization rollback of all handoff records, deferral of
attempt/notification/plan/result/remote-task evidence, grouped-receipt deferral,
configured-source enforcement, successful transfer and replay, changed-routing
rejection, preserved original context and zero task creation. Migration 171 was
applied by the bundled native migration runner. Strict all-target Clippy passed.

### Atomic transfer of untouched legacy issue queues

`forgejo_legacy_group::transfer` moves a complete group of up to 128 untouched
receipts for one configured repository/issue. It takes the same legacy issue
advisory lock, excludes inbox writes during classification/commit, and checks
workspace authority before and after the transfer. Any attempted receipt,
unmigrated completed receipt, partial prior transfer, oversized group or existing
native issue receipt leaves the entire group for reconciliation. Fully migrated
groups replay without creating receipts; changed enrollment is rejected.

Migration 172 adds an optional legacy delivery ordering key. Group transfer
preserves the source received timestamp and the old delivery-ID tie-breaker.
The native consumer uses that tie-breaker for transferred receipts and its
existing delivery key for ordinary intake. Thus equal-timestamp legacy comments
do not reorder solely because native logical keys differ from old digest IDs.
The old records and transfer journal remain available for audit.

The grouped runtime method shares the same pinned caller and workspace OPA
checks as isolated transfer. No provider or task creation occurs during the
handoff. Attempted-work reconciliation and automatic drain wiring still remain.

Validation: PostgreSQL tests passed both isolated and grouped handoff. Group
coverage proves rollback of every receipt/journal update on late denial,
attempted-row deferral, replay and changed-routing rejection. The actual native
consumer selected three equal-timestamp receipts in the original legacy order.
The existing authenticated issue-runtime/workflow integration also passed with
normal receipts after the consumer change. Strict all-target Clippy passed.

### Native worker discovery of untouched legacy queues

The owned Forgejo worker can now run the verified legacy group transfer using
an explicit `legacy_inbox_api_base` and the existing issue repository enrollment.
Discovery is bounded to eight groups per tick, with numeric pagination so an
early attempted group does not starve later untouched work. The scan and each
transfer reauthorize the pinned service subject; transfer remains atomic under
the legacy issue lock. Reports distinguish transferred receipts, queues needing
reconciliation, and transient errors. This does not retire the Python legacy
drain for attempted work or complete the application cutover.

Validation: the PostgreSQL integration fixture passes with ten discovered issue
queues across two pages, an untouched queue transferred once, attempted queues
reported without dispatch, and authorization rejection leaving native receipt
counts unchanged. The same fixture verifies original queue ordering through the
native consumer. This is local database coverage, not a deployed worker claim.

### Remove the unused Python receipt writer

Removed `forgejo_inbox.accept` and the entire Python `forgejo_delivery_claim`
module after confirming there were no remaining production callers. New intake,
identity normalization, immutable receipt storage and old-claim recovery now
belong to Rust. The Python drain remains for attempted legacy workflows; its
regression tests insert pre-cutover database fixtures directly rather than
calling a retired API. Python webhook rejection tests now assert no storage or
provider access, and the drain's database-unavailable check remains covered.

Validation: 37 Python tests pass against a disposable PostgreSQL database where
needed, including worker retries, cancellation, acknowledgement response loss,
issue locking, execution ownership and Temporal handoff. Three native event
parser tests and the native PostgreSQL immutable/deduplicated intake test pass.
The touched Python files pass Ruff. No legacy receipts or database tables were
deleted by this code removal.

### Verify checkpointed legacy provider tasks in Rust

`forgejo::legacy_task` adds the read-only provider check needed before adopting
attempted legacy inbox work. It first validates the receipt digest and configured
repository/API base using the existing legacy projection. It reconstructs the
original Python dispatch key from the frozen issue/PR/related-PR plan, requires a
saved native task ID, and rejects an inconsistent saved dispatch result.

The client uses only the configured loopback Forgejo gateway and a fixed task-ID
GET path. It compares returned ID, issue/PR, operation, key, head, source, comment,
and actor with the saved intent; unknown statuses or missing evidence fail
closed. Caller authorization runs before parsing, before the request, and after
the response. The returned observation contains only task ID, status and key,
not provider credentials, prompts or display URLs.

This component does not yet adopt work, mark legacy receipts acknowledged,
modify remote status or replace the legacy drain. Its caller must authorize the
persisted row and revalidate the database snapshot in the authorization callback;
atomic ownership transfer and reconciliation of tasks lacking a saved ID remain
required before retiring the Python execution path.

Validation: four native tests pass for frozen issue/PR/related-PR keys, remote
identity mismatch, missing checkpoint evidence, fixed authenticated GET routing,
and revocation before and after the request. Provider tests use a local HTTP
fixture; they do not establish compatibility with a deployed Forgejo instance.

### Authorize legacy task verification against fresh database snapshots

`postgres::forgejo_legacy_task::verify` connects the native provider verifier to
persisted receipts. Each read uses a read-only repeatable-read transaction,
checks workspace authorization, validates the receipt's repository/base/digest,
and rejects an existing ownership-transfer ledger entry. Provider callbacks
repeat these checks and compare the entire receipt and workspace snapshots;
concurrent changes produce a conflict rather than accepted stale evidence.
Database transactions end before network I/O.

The runtime method pins the original authenticated subject and uses the existing
issue-workspace authorization path on every snapshot. It returns a bounded task
observation plus the source receipt digest. This is verification evidence only:
no receipt state, task, ledger entry, provider status, or execution ownership is
changed. Atomic adoption and recovery of attempts without a checkpointed task ID
remain outstanding before the Python drain can be deleted.

Validation: the PostgreSQL integration test passes with a local provider fixture.
It covers missing tenant scope, authorization refusal before and after provider
I/O, exact-row mutation during the response, an unchanged successful snapshot,
and zero created native receipts, transfer records or tasks. A concurrent writer
completes while the provider request is in progress. This is local integration
coverage; deployed Forgejo compatibility and ownership adoption remain unproven.

### Fence legacy stage admission after native ownership transfer

Before adding adoption of checkpointed tasks, the legacy `execution_ownership`
context now checks the native transfer ledger while holding the same issue
advisory lock used by Rust transfer. Any transferred receipt for the provider,
repository and issue blocks every legacy task ID and attempt from admitting a
new stage. This prevents an older task from bypassing a successor's transfer.
Missing-ledger installations retain their pre-migration behavior; database
errors do not yield execution ownership. Rejection still releases the lock.

Validation: 38 selected Python tests pass against a disposable PostgreSQL
instance, including initial/retry rejection, different task IDs, provider/repo/
issue isolation, empty or absent ledgers, and lock release after rejection.
The changed Python files pass Ruff. This is a prerequisite, not completed live
adoption: legacy status publication and finalization still have writes outside
this stage-admission lock and must be fenced before transferring active tasks.

### Keep legacy publication inside issue ownership

Legacy direct-stage and fix activities now retain their existing issue lock
through checkpoint reads, status updates and progress publication. Review
progress reacquires ownership before publication. Finalization requires a
configured provider and positive issue number, acquires the same ownership
context, and holds it through both terminal status and comment operations.
The native transfer ledger therefore fences these writes, including late
finalizers, before any provider side effect.

Validation: 53 selected Python tests pass, including a real PostgreSQL test that
asserts the issue lock remains held during status, comment reads and comment
writes, and verifies that transferred receipts prevent both direct-stage and
finalizer effects. Replay/idempotency and finalizer message regressions pass.
The new database test passes Ruff; the legacy activity/integration files retain
pre-existing lint findings. Formal review publication and cancellation callbacks
still require a separate ownership audit before active-work adoption is safe.

### Fence legacy formal review publication

The Temporal review-publication activity now acquires legacy issue ownership
before calling the provider-writing review implementation. It uses the original
issue number when present (rather than confusing the issue with its PR), requires
the configured provider base to match the saved task, and reloads the task under
the lock. Changed ownership metadata is rejected. Rust review owners retain the
read-only path that returns their already-recorded publication result.

Validation: 62 selected Python tests pass, including PostgreSQL assertions that
publication holds the issue lock, changed metadata prevents publication, and a
native ownership-transfer entry blocks publication entirely. The new test passes
Ruff; pre-existing activity-file lint findings remain. Cancellation still needs
migration: its native-review branch currently targets a legacy Temporal workflow
and directly marks the task cancelled, which does not establish cancellation of
a Rust-owned execution. Active-work adoption remains disabled pending that work.

### Route native review cancellation through Rust

Added an authenticated review-owner cancellation route backed by the existing
`cancel_forgejo_owner` runtime operation. The strict request carries owner, tenant,
workspace, repository, PR/head and attempt; the runtime checks the actual caller,
workspace policy, persisted owner and attempt before cancellation. Its response
separates committed cancellation from notification delivery.

Removed the Python activity branch that signalled a legacy review Temporal
workflow and directly marked the native owner cancelled. A temporary standard
library bridge now calls the native route with a reloadable bearer-token file
and a loopback-only destination. It does not retry through SQL or infer successful
cancellation from HTTP errors. Python's cancellation helper for legacy execution
tasks remains to be migrated. Worker process termination acknowledgment remains
a separate requirement from committing cancellation state.

Validation: two native route tests, 40 Python bridge/activity regression tests,
and the PostgreSQL TCP runtime integration suite pass. The runtime fixture checks
rejection without the service credential, success through the authenticated
route, and cancellation of the admitted child run. Strict native Clippy and
Ruff for the new bridge/tests pass. These checks do not establish deployed
credential provisioning or confirmed worker process termination.

### Native cancellation transaction for legacy execution tasks

`postgres::forgejo_legacy_cancel` implements cancellation for tenant/workspace-
bound legacy Temporal tasks under the shared issue lock. It verifies the saved
provider, repository, issue and legacy workflow provenance, and rejects issues
already transferred to Rust. Authorization covers both workspace and task and
is repeated before commit.

Unclaimed pending/queued tasks and their queued runs are cancelled atomically.
Running work instead records the existing durable execution cancellation intent,
bound to worker, run and resume attempt, without clearing the lease or marking
the run terminal. Repeated requests reuse that intent. Unknown, ambiguous or
unowned active-run states fail closed. Terminal tasks with active runs are not
reported as completed cancellations.

This transaction is not yet exposed through a legacy execution cancellation
route or wired into the remaining Python helper. That routing, notification and
worker acknowledgment integration remains required before removing the helper.

Validation: the PostgreSQL integration test passes after the final query change.
It verifies authorization rollback for both unclaimed cancellation and running
intent insertion, shared-lock contention, issue mismatch rejection, idempotent
intent reuse, preservation of running status/lease/attempt, and refusal when the
worker lease owner is missing. Strict native Clippy passes. Worker termination
and Python-to-native routing are not claimed by these transaction tests.

### Route legacy execution cancellation through Rust

Added `/v1/agent/forgejo/legacy-task/cancel`, backed by the tested legacy
cancellation transaction. The runtime pins the authenticated subject and checks
task-write permission plus writable workspace access at each authorization
boundary. Task metadata and the transfer ledger remain authoritative for scope.
The API separates HTTP 200 completed/terminal cancellation from HTTP 202 pending
worker acknowledgment; a committed stop request is not reported as completed.

The legacy Temporal callback now uses this route through the same standard-
library loopback bridge as review-owner cancellation. Pending, failed or malformed
responses raise an activity error for retry. Removed `forgejo_agent_controls.py`
and its direct task/run updates. The remaining callback is a transport adapter;
worker acknowledgment integration and deployed credential configuration remain
required for end-to-end running cancellation.

Validation: the final source passes the PostgreSQL issue-runtime integration
suite, two native route tests, 46 Python bridge/activity regressions, strict
native Clippy, and Ruff for the bridge/tests. The runtime fixture exercises
unauthorized and foreign-tenant rejection, queued cancellation, repeated running
requests returning HTTP 202, and preservation of running lease state. No test
claims that a live worker process has acknowledged termination.

### Retire the Python transient-retry policy and SQL probe

Removed `a2a_server/transient_retry.py`, its three Python regression test files,
and `scripts/verify_transient_requeue.py`. The module had no remaining application
callers. Its source blob exactly matches the recorded 220-case native
compatibility fixture (`1334a2429a879d68744bf7e30c19f9c6905a092f`); that fixture
and provenance are retained. Rust now also explicitly tests the original
observed streaming/provider errors and session continuity over repeated retries.

The replacement PostgreSQL check calls the actual Rust claim/release operations,
not a copied SQL update. It verifies tenant rejection, one committed retry,
preserved repository and resume-session metadata, a failed old run, duplicate
release rejection, delayed reclaim, a new run ID, and terminal failure when the
retry budget is exhausted. Docker supplies an isolated database with bundled
migrations. `docs/operations/retry-verification.md` gives the replacement commands.

Validation: all four native retry tests (including the compatibility fixture),
the focused PostgreSQL release test, and strict native Clippy pass. The separate
legacy live-server verification script remains to be migrated; these checks do
not claim deployed HTTP/identity coverage or full application cutover.

### Retire Python task orchestration and worker-routing helpers

Removed the unused `task_orchestration.py` and `task_routing.py` modules plus the
two Python orchestration test files. Searches found no remaining application or
tooling callers before removal. Their source blobs exactly match the retained
native compatibility fixtures: orchestration
`7db65e23ed6f01c89e3d2c331a205aef603c4dae` and worker helpers
`efced68a1faef67bbaf1b02bd47b543b0829196e`.

Native task preparation already calls the Rust routing policy. The retained
suites cover complexity, tier limits, runtime capabilities, model/personality
selection, configuration and worker eligibility. Added an explicit regression
for reasoning-qualified model references through normalization and selected
task metadata. `docs/operations/routing-policy.md` records the existing settings
and native verification command. No provider dependencies were added.

Validation: all nine tests across `routing`, `routing_selection`,
`routing_config`, and `worker_routing` pass, as does strict native Clippy.
This removes 872 Python lines; it does not establish deployed worker dispatch
or complete the remaining application migration.

### Retire the unused Python external-metadata sanitizer

Removed `task_metadata_trust.py` and its Python tests after confirming no
application or tooling callers remained. The native REST task-creation and MCP
task/message entry points already reject arbitrary metadata and undeclared
fields. They construct execution metadata from explicit request fields and
verified identity rather than passing caller metadata through a sanitizer.
This existing native contract is stricter than the Python helper, which kept
ordinary metadata while stripping reserved keys.

Added a documented, hand-written fixture containing every legacy reserved key,
the original forged automation claims, identity overrides and an ordinary
metadata key. Three native regression tests verify REST preparation and MCP
task/message normalization reject these top-level and nested claims. REST
preparation also verifies that accepted input receives the verified tenant/user
identity without invented trusted workflow provenance. The stale Python
middleware comment was corrected; its route policy was not changed.

Validation: all three new tests and strict native Clippy pass. No remaining
Python imports or calls reference the deleted sanitizer. These tests cover
request preparation, not deployed authentication or the complete migration.

### Native task-status audit recording and history

Replaced the unused Python `task_status_audit.py` helper. Migration 173 records
actual run status changes through a PostgreSQL trigger in the same transaction
as the change. Audit insert failures roll back status changes; equal-status
updates add no row. Existing history is retained, including its deletion cascade,
and nullable legacy statuses remain representable. No prior transitions are
invented for existing runs.

`postgres::task_status_audit::history` provides bounded, ordered history after
checking both task and run tenancy. Shared row locks keep ownership stable while
the caller's task authorization is checked before and after the read. Database
or authorization failure is an error, not an empty result. The recorded actor is
explicitly the database role, not an inferred human identity. This internal
repository API does not introduce an HTTP endpoint.

Validation: six migration tests, the focused PostgreSQL audit test, the real
claim/retry/release integration test, and strict native Clippy pass. The audit
test covers migration replay, historical rows, same-status updates, rollback,
audit failure, ownership locking, denied/foreign access, limits, stable ordering,
NULL status transitions and deletion. Operational notes are in
`docs/operations/task-status-audit.md`. This does not mark full application
cutover complete.

### Retire the Python task queue

Removed the unused Python TaskQueue implementation, its startup singleton, and
its dataclass/model-string tests (771 Python lines). Native queue admission,
claims, leases, completion, cancellation and recovery remain the execution
paths. Existing tasks and task_runs data are retained.

Native queue list/detail projections now include model_ref, target_agent_name,
required_capabilities, deadline_at, routing_failed_at and routing_failure_reason.
The runtime regression checks persisted routing fields through authenticated
MCP listing and REST detail while retaining user/tenant isolation checks.
Native routing-selection tests cover model normalization. Operational usage is
in docs/operations/native-queue.md.

Validation: the full native_runtime_over_tcp_rechecks_tenant_ownership test
passes against disposable PostgreSQL (206.56 seconds), alongside three queue
unit tests, two routing-selection tests and strict native Clippy. A mocked
Python pool startup/reuse check passes after removing singleton initialization.
This does not establish deployed authentication or complete application cutover.

### Retire unused Python Git credential models

Removed `git_auth_models.py`: neither `GitAuthConfig` nor `GitHubAppAuth` had
remaining application, script, or test callers. Native PAT/OAuth storage uses
tenant/workspace-bound Vault records and exact HTTPS remote checks. GitHub App
installation bindings use the native operator configuration and signed,
repository-scoped token exchange. These are separate credential paths, rather
than interchangeable variants of an unvalidated workspace payload.

The native README now reflects the already-retired Python credential endpoint.
The remaining Python webhook credential writer is still required and retained;
this change does not migrate or delete existing Vault records.

Validation: the real, isolated Vault integration test passes, including scoped
Git token storage and explicit legacy imports. All three native GitHub workspace
credential tests pass, covering signed exchange, revoked authorization and exact
workspace/repository enrollment. No production credentials or services were used.

### Retire legacy bridge execution mutations

Removed AgentBridge.update_task_status and AgentBridge.cancel_task after tracing
all remaining callers: neither is used by the application. Worker execution
mutations use the native claim, renewal, completion and cancellation routes.
The bridge still creates tasks for legacy Forgejo dispatch. Its task creation
upsert retains metadata, including session references supplied by that caller.

Removed task_execution_persistence.py and its second, unscoped task UPDATE.
After removing the unused status mutators, the only _save_task call constructs
a new task with no executing worker or session, so that follow-up UPDATE is
not part of an active creation path. The legacy status-setter test and helper
SQL-shape test were removed; the task metadata persistence test remains.

The native runtime regression now explicitly verifies that successful lease
renewal and rejected renewal replay preserve both task/run start timestamps
and the assigned worker. Its existing checks cover session persistence during
release and rejection of a session from another workspace. This change does
not claim that in-flight process cancellation or the application cutover is
complete.

The unused database status updater and pending-task selector, plus the matching
bridge selector, were also removed. Existing row conversion and task-listing
order are retained. The final focused Python run passes all 58 tests covering
metadata persistence, partial dispatch repair, workflow projections, native
cancellation forwarding and task ordering. Strict native Clippy passes.
The full native runtime integration test also passes (202.87 seconds), including
the new execution-timestamp assertions.

### Remove the legacy task cache and callback layer

The Python bridge now retains workspace registration and task creation for its
remaining Forgejo producer. Removed unused task detail/list readers, database
row hydration, the replica-local task cache, workspace-list aliases and event
callback registries. No application callers remained for those interfaces.
Creation no longer schedules a callback coroutine with no subscribers.

Removed the unused monitor ingest-token and current-user helpers; the monitor
module retains its workspace startup/rehydration support. This does not change
the active policy middleware or native authentication.

Replaced the Python cache-refresh test with an explicit native PostgreSQL
regression: after an independent connection updates task status and result,
the same repository returns the new state while the prior value stays unchanged.
The surrounding native test also checks tenant exclusions, cancellation and
commit failures. It passes against a disposable database (5.76 seconds).
All 76 focused Python regressions and strict native Clippy pass. A direct
AgentBridge.create_task smoke check with mocked persistence confirms that the
remaining producer writes a pending task and preserves model/source metadata.
The full application migration is still incomplete.

### Retire the duplicate Python model selector

Removed the unused MODEL_SELECTOR, MODEL_SELECTOR_KEYS and resolve_model from
the legacy bridge. All 28 selector entries were compared directly with the
native routing/selectors.json and matched exactly. No Python application,
script or test callers remained. The bridge accepts the model already selected
by its caller; the native router retains alias resolution and compatibility
fixtures. This removal does not select a new deployment model.

Validation: seven native routing-selection, configuration and dispatch tests
pass. The focused Python run has 44 passes and one pre-existing deployment-pin
failure: committed deploy/argocd/application.yaml selects
openai-codex/gpt-6-astra-fast:high, while test_approved_model_pin.py expects
openai-codex/gpt-5.6-luna-fast:max. Both values were verified in HEAD and are
unchanged by this removal.

### Retire unused Python worker, workspace and conversation persistence

Removed 21 database helpers and three unused codebase aliases after checking
application, script, test and internal references. This removes 662 Python
lines: worker mutation/lookup helpers, workspace deletion/listing/path lookup,
session and message CRUD/row conversion, and workspace sync metadata setters.
These operations already belong to the native worker/workspace/conversation
implementations. No tables, rows or migration files are removed.

Retained worker discovery for legacy routing; workspace upsert/get and the
upsert_codebase alias for Forgejo dispatch; task upsert/get/list; tenant context
and lifecycle helpers; and startup/migration handling. Unrelated local migration
changes are excluded from this retirement commit.

Validation: 84 focused Python regressions pass, including schema startup,
worker visibility, legacy dispatch and native cancellation forwarding. All 11
native conversation-record and connected-worker tests pass. A syntax/reference
check confirms the remaining database module does not reference any removed
helper or alias. Full application cutover is still incomplete.
The native PostgreSQL conversation/runtime integration test also passes
(171.23 seconds), including tenant ownership checks and failure recovery.

### Native configurable task claim order

Closed the queue-order parity gap before deleting the remaining unused Python
task-listing implementation. Native pending discovery and extended claims now
honor CODETETHER_TASK_CLAIM_ORDER: newest task first by default, or oldest first
for a case-insensitive, whitespace-trimmed oldest value. Priority takes
precedence; task IDs break equal timestamp ties. Null values sort last. The
configuration is passed as a boolean SQL parameter, never interpolated.

Removed db_list_tasks, its task_claim_order helper/constants and their Python
tests. No remaining Python callers used the listing. Native history listing
is unaffected; native admission and claim authorization remain unchanged.
Operational configuration is documented in docs/operations/native-queue.md.

Validation: native setting parsing and a real PostgreSQL regression for
both query paths pass, covering priority precedence, both recency directions
and stable ties. All 56 focused legacy Python tests and strict native Clippy
pass. The remaining task get/upsert helpers still support legacy producers.
The full native runtime-over-TCP integration test also passes (198.52 seconds).

### Retire unused Python tenant lifecycle helpers

Removed create_tenant, get_tenant_by_id, list_tenants, update_tenant and
update_tenant_stripe from the Python database module, plus the unused UUID
import (213 lines). Searches found no external callers; only the removed
update helpers called get_tenant_by_id. The realm lookup and row conversion
remain for legacy Keycloak, user-auth and tenant middleware callers. No tenant
or billing records are changed.

Validation: 158 Python authentication, policy and schema-startup tests pass
with a dummy DATABASE_URL. Nine native billing, realm and signup-storage tests
pass; the real Keycloak realm-import test is not run. Native PostgreSQL tests
for Keycloak tenant resolution/worker-impersonation denial and tenant provisioning
with failure recovery both pass (5.63 and 9.17 seconds). These use isolated
databases and synthetic gateways; they do not prove deployed login or complete
the remaining Python migration.

### Machine-readable native migration reporting

Added codetether-migrate --json as the integration boundary for replacing the
remaining Python schema initializer. It emits one object with applied/skipped
migration names and an empty failed array only after the migration plan
succeeds. Errors remain nonzero exits with fixed diagnostics; no success object
is emitted. Earlier migrations may already have committed when a later one
fails. The existing human-readable mode remains available.

The Python startup wrapper and native migrator currently use the same advisory
lock. The wrapper must release ownership of that lock before it delegates to
the native command; nesting the two would deadlock. This commit provides the
reporting boundary only and does not yet replace that startup wrapper or remove
Python schema creation.

Validation: both CLI parser tests pass. The standalone copied-binary PostgreSQL
test passes on the final source (11.19 seconds), including initial JSON reports,
repeat skipped names, database selection, creation and secret-free failure
without JSON success output.
Strict all-target native Clippy also passes.

### Move legacy Python schema startup onto the Rust migrator

Removed the Python table initializer and numbered migration loop. The remaining
Python database helper now delegates to codetether-migrate --json, whose bundled
plan owns base schema creation, migration tracking, transactions and the advisory
lock. All 69 statements from the final Python initializer matched the retained
base-schema fixture before deletion. The prior local numbered-file/transaction
fixes are superseded by the native migration implementation.

The startup hook runs before routers and background services. It no longer opens
a second connection holding the same advisory lock as the child. Pool creation
waits for successful migration and never publishes a partially initialized pool.
The temporary subprocess shim uses no shell, passes the URL through environment,
bounds output to 64 KiB and execution to 180 seconds, validates reports, and
kills/reaps the child on cancellation or timeout. Invalid output and nonzero
exit stop startup. Custom migration directories are explicitly rejected.

Validation: all 69 schema statements match the existing native fixture; six
native migration tests pass. All 221 selected Python regressions pass, including
concurrent startup, failed initialization/retry, fragmented/invalid/oversized
output, missing binary, timeout and cancellation. A disposable Docker PostgreSQL
integration exercised the real Python shim and native executable, confirmed
perpetual_loop_iterations exists, verified concurrent pool reuse, and replayed
startup with every migration skipped. Its database/container were removed.
No shared development database or production service was migrated.

The native binary must be built or installed for remaining Python services;
selection and build instructions are in rust-api/README.md. The full Python
application migration remains incomplete.

### Native RLS catalog diagnostics and legacy utility retirement

Added codetether-db-diagnostics --rls-status. It reports the five legacy tenant
tables in one read-only catalog snapshot, including missing tables, enabled and
forced flags, and policy counts. Unlike the removed Python query, it reads
relforcerowsecurity from pg_class. Missing tables prevent overall enabled=true;
query failures remain errors. No policies, row data or audit history are changed.

Removed the unused rls.py module and seven unused database wrappers for context
inspection, tenant query convenience, disabling RLS and status inspection.
Searches found no application or tooling callers outside that unused module.
Active tenant/admin scopes and run_server.py's enable/configuration helpers
remain. Explicit administrative SQL and its optional audit table/function are
retained; removing unused Python audit helpers does not imply native automatic
audit capture. Operational boundaries are in docs/operations/rls.md.

Validation: 199 focused Python regressions pass, along with the native diagnostic
CLI test and strict Clippy. A real PostgreSQL test passes (4.65 seconds) for
missing tables, mixed/full enablement, forced flags, policy counts and unchanged
row data. This is a catalog diagnostic, not proof of deployed tenant isolation
or completion of the full application migration.
