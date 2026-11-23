# Native worker execution contract

The standard-library-only API in `rust-api/` serves these routes through its
production executable. It verifies SPIFFE JWT-SVID signatures against the
configured trusted bundle and resolves tenant and active worker authority from
PostgreSQL. This is the worker claim/lease contract used alongside A2A/MCP.
Full deployment validation with the separate `codetether-agent` executable
remains a cutover requirement.

## Identity and storage

Every request requires a verified worker identity and tenant. Body fields do
not establish either. An optional `worker_id` must match the verified identity.
A task must belong to that tenant, and its worker registration must be active.
State changes use native PostgreSQL transactions over an explicitly configured
Unix socket or PostgreSQL TCP endpoint. They never reconnect and replay a
failed write automatically.

## Claim, checkpoint, complete

| Request | JSON body | Successful result |
| --- | --- | --- |
| `POST /v1/agent/tasks/{id}/claim` | Optional `lease_seconds`, integer 1–3600, default 600 | Run receipt including `run_id`, lease owner/expiry, checkpoint and sequence |
| `POST /v1/agent/tasks/{id}/renew` | Required `run_id`; optional `lease_seconds`; optional paired `checkpoint_seq` and `checkpoint` | Lease receipt including expiry, heartbeat time, checkpoint sequence/time |
| `POST /v1/agent/tasks/{id}/complete` | Required `run_id` and `status`; optional string/null `result` and `error` | Terminal run receipt including status, completion time and runtime |
| `GET /v1/agent/tasks/{id}/run` | No body | Latest recorded run owned by this worker, with task/run status, lease, checkpoint, result and error |

Claim checks durable workspace ownership, targeting and capabilities. Concurrent
workers cannot claim the same task while its lease is held. An expired lease
can transfer to another eligible worker without losing its checkpoint. A
same-worker claim may return the existing run; it is not evidence that a second
executor should start. Worker-side duplicate-delivery handling remains required.

Renewal requires the exact running run and current, unexpired lease. It cannot
resurrect an expired/completed run. Within the execution deadline it preserves
or extends the lease. A checkpoint is a JSON
object bounded to 512 KiB when encoded, paired with a positive 32-bit integer
sequence. Its sequence must strictly exceed the stored sequence. Duplicate or
older checkpoint writes reject the entire renewal, leaving both lease and
checkpoint unchanged. Renewal without checkpoint fields preserves saved progress.

The execution deadline is the run's original `started_at` plus its stored
`task_timeout_seconds` (600 seconds when null). Claim, renewal and run-read
receipts expose `execution_deadline`. Claims and renewals cap lease expiry at
this deadline; reclaiming a run never resets its start time. At or after the
deadline, claims, renewals and completions conflict. Legacy leases extending
beyond the deadline are capped on renewal and do not permit late writes.
The internal `postgres::execution_timeout::sweep` operation finalizes expired
tasks and runs as failed in one transaction, scoped to a trusted scheduler tenant
and bounded to 1–100 tasks per call. It skips locked tasks and ambiguous records
with multiple active runs. Only confirmed commits publish terminal snapshots;
publication errors are counted separately. `postgres::timeout_worker::Worker`
owns periodic sweeps for one configured tenant, records outcome counters, and
supports interruptible shutdown. An unknown commit halts that worker instead of
retrying automatically. Starting these services in the production executable
and stopping remote execution remain integration work; a sweep does not stop a
remote process.

Completion accepts `completed`, `failed`, or `cancelled`. The current worker
must own both the running task and its unexpired run lease. Task and run terminal
updates commit together. Duplicate completion conflicts rather than overwriting
results. Completion publishes the exact task snapshot captured in the transaction
only after commit confirmation. Publication failure preserves HTTP 200 and adds
`X-CodeTether-Publication-Errors: 1`. Delivery is not yet durable or retried.

## Failure handling

User-authorized cancellation through the REST/MCP execution repository remains
limited to pending or assigned tasks. It atomically cancels their queued run
records as well as the task, preserving terminal run history. Legacy queued
runs without a tenant inherit their verified parent task's tenant. A running
active run or conflicting run tenant rejects cancellation; marking a task
cancelled is not a substitute for stopping an already-running worker process.

All responses use `Cache-Control: no-store`.

- 401: missing or invalid identity.
- 403: worker mismatch, foreign tenant, or ineligible ownership/routing.
- 404: no run visible to this worker on the read endpoint.
- 405: unsupported method; `Allow` identifies `GET` or `POST` for the route.
- 409: lease/state conflict, stale checkpoint sequence, or repeated completion.
- 413/415/422: oversized body, unsupported content type, or invalid fields.
- 503: unavailable dependency or an explicitly named unknown commit outcome.

An unknown commit outcome does not prove rollback. Reconcile durable state before
retrying a write. The run read returns a consistent task/run snapshot and filters
both task ownership and run tenant/lease owner. Missing, foreign, or no-longer-owned
state returns 404; this is not proof that an earlier write rolled back. The read
does not grant or renew a lease. Actual production worker reconciliation remains
to be connected; do not infer a safe retry from an error response alone. These task
operations do not yet supply worker polling, automatically finalize timed-out
tasks, or replace notification delivery and retry services.

## Verification

`./rust-api/check.sh` runs dependency checks, strict Clippy and the regular suite.
`./rust-api/check.sh postgres` exercises disposable PostgreSQL databases, including
native HTTP requests with synthetic test-only credentials, competing claims,
checkpoint recovery, stale leases, tenant isolation and deferred commit failures.
The `executable_spiffe_resolves_durable_authority_and_worker_ownership` test
launches the actual API binary against disposable PostgreSQL, using signed
fixture JWT-SVIDs and a local OPA response stub. It covers trusted-bundle
rotation, durable identity resolution, SSE task discovery, claim, output,
checkpoint heartbeat, completion, and rejection of foreign or inactive workers.
Run it directly with:

```bash
cargo test --manifest-path rust-api/Cargo.toml --locked --offline \
  --test postgres_wire \
  executable_spiffe_resolves_durable_authority_and_worker_ownership \
  -- --ignored --exact
```

This verifies API-side cryptographic authentication and task lifecycle, not a
live SPIRE installation, real OPA policy evaluation, or execution by the separate
worker binary. Those remain deployment gates.

### Task submission notifications

The shared native HTTP runtime sends `task_available` through the existing
connected worker registry after a new task's PostgreSQL commit succeeds. It
rechecks durable workspace ownership and applies tenant, capability, target,
and persona restrictions; advertising a workspace does not grant access.

Creation returns `201` once committed, including when no worker is connected.
`X-CodeTether-Workers-Notified` counts queued notifications, not acknowledgements
or execution. A notification failure adds `X-CodeTether-Notification-Errors: 1`;
the separate event publisher still runs and retains its own publication-error
header. Delivery can be partial on failure, so the notified count is omitted in that case. These errors do not roll back or
resubmit the task. A failed or uncertain commit emits no notification.

This connects task creation to the in-process registry. Production identity
verification and activation of the worker event HTTP endpoint remain required
before the standalone binary can serve this flow.

### Worker event subscription

Use `Runtime::handle_outgoing` when serving native routes. It serves the existing
`GET /v1/worker/tasks/stream` SSE path as well as the buffered API routes. The
worker must first have an active PostgreSQL registration. Its ID and tenant come
from the credential verifier; its name and capabilities come from that row.
Query parameters and request bodies are rejected, and browser Origin headers
are not accepted on this worker endpoint. `Last-Event-ID` resumes the existing
bounded replay protocol. A `connected` announcement precedes replay and live
notifications without replacing replayed frames.

Before every frame (including keep-alives), the stream checks that the durable
worker still belongs to the same tenant, is active, and retains its original
name and capabilities. A deletion, change, or database failure closes delivery.
The client must reconnect after updating its registration. The stream does not
hold a database connection or transaction between frames. Task notifications
remain hints; claims and leases are authoritative.

This endpoint is exercised through the shared runtime with a supplied test
identity verifier. Production credential verification and standalone binary activation remain
unfinished. Stream verifiers must now supply the verified credential expiry;
request-only verifiers reject stream authorization by default. The transport
closes at that deadline, checking both wall time and monotonic elapsed time,
including while idle and after potentially slow authorization lookups. A
reconnect requires newly verified credentials. This expiry bound does not
implement upstream credential revocation or cryptographic verification.

### Discovering missed task notifications

Workers can call `GET /v1/worker/tasks/pending` after connecting and after finishing
work. This read-only endpoint returns `{ "tasks": [...], "has_more": false }`
using verified worker identity. It does not depend on an active SSE connection.
It filters fresh pending tasks by the worker's active registration, durable
workspace ownership, tenant, target worker/agent, and required capabilities,
then applies stored persona restrictions to each returned task.

Results contain at most 100 tasks and roughly 1 MiB of task JSON, ordered by
priority (descending), creation time, and ID. When `has_more` is true, process
available tasks and poll again. Discovery grants no execution lease: claim the
selected ID using the existing claim endpoint, and handle a competing claim.
Tasks with an active queued/running run are excluded; use run reconciliation
and the existing claim-by-ID flow for interrupted executions. This endpoint
currently covers owned workspaces, not global or unassigned tasks.

### Discovering unfinished runs after restart

`GET /v1/worker/runs` returns the verified worker's unfinished run snapshots as
`{ "runs": [...], "next_cursor": null }`. Follow a non-null cursor with
`?after=<URL-encoded cursor>`. Pages contain at most 100 runs and approximately
1 MiB of snapshot JSON. They are ordered by task ID; this is live pagination,
not a frozen snapshot of concurrent changes.

A result requires an active same-tenant worker, a running task currently assigned
to that worker, and exactly one active run, also owned by that worker and tenant.
The projection includes checkpoints, lease expiry and execution deadline; it
excludes prompts, task metadata and provider settings. Expired leases remain
visible for reconciliation. Discovery does not grant execution authority: use
the existing claim/renew endpoints to establish a valid lease, and do not resume
a task whose claim is rejected. Ambiguous multiple-active-run records are
excluded rather than selecting one arbitrarily. This endpoint makes recorded
run IDs discoverable; automatic worker restart orchestration remains to be wired.

### Retrieving input for a reclaimed run

After successfully claiming or renewing a run, a worker can read
`GET /v1/agent/tasks/{task_id}/input?run_id={run_id}`. The response contains the
scoped `task`, `run_id`, `lease_expires_at`, and `execution_deadline`. It requires
an active same-tenant worker, current task ownership, the exact running lease,
and both deadlines strictly later than request time. Conflicting active runs,
foreign/missing runs, completed tasks, and expired leases return no input.
Workspace ownership is rechecked, with the same global/clone exceptions used by
claims. Stored persona restrictions are applied before returning the task.

This read never grants or extends a lease. Workers must still renew before
expiry and handle a rejected claim/renewal by stopping execution. This supplies
the server-side input retrieval step; worker-side automatic restart recovery
and production authentication are still not connected.

### Release with bounded transient retries

`POST /v1/agent/tasks/{task_id}/release` accepts the same `run_id`, terminal
`status`, optional `result`, and optional `error` as `/complete`. It applies the
existing transient-failure policy to the durable task metadata. The retry limit
comes from `CODETETHER_TRANSIENT_RETRY_MAX_ATTEMPTS` (default three). `/complete`
continues to record an unconditional terminal outcome.

On a retryable failure, one transaction marks the current run failed, clears its
lease expiry, returns the task to pending, clears its worker assignment, and
persists incremented retry metadata and `retry_available_at`. The response says
`requeued: true`, reports the pending task status and availability time, and
retains the failed run's status. Backoff starts at 30 seconds. Queue discovery
and direct claims reject the task before that stored time. At the boundary, a
new claim creates a new run while preserving the old run for inspection. Workers
must poll the pending queue after backoff; no in-memory timer owns the retry.

Permanent failures and exhausted retries remain terminal with `requeued: false`.
Publication happens only after the transaction commits; publication failure does
not undo a release. An uncertain commit must be reconciled before retrying the
request. Migration `041_task_retry_availability` adds the durable timestamp.
Release accepts an optional `session_id` after the worker has synchronized that
session into the task workspace. Foreign, missing, or reassigned sessions are
rejected. A prior session with a transcript stays in `session_id`, while the
reported session is stored as `worker_session_id`; retry planning uses this
metadata to preserve continuity. Session metadata changes commit or roll back
with the release. Diagnostics remain uninterpreted, matching the Python endpoint. External
notification and workflow hooks remain unconnected.

### Loop completion feedback

Native HTTP completion and release now apply completed/failed task results to
linked perpetual-loop iterations after the task transaction commits. Pending
retries do not finish an iteration. The hook rechecks durable task/loop linkage
and tenant ownership; iteration completion and next-state changes commit in one
transaction. Repeated delivery skips completed iterations, and a late older
iteration cannot replace a newer iteration's state. Task-result parsing supports
JSON, fenced JSON, and a 500-character plain-text summary, matching the existing
Python flow.

A hook failure does not undo the task outcome or suppress the normal publisher.
HTTP reports `X-CodeTether-Loop-Feedback-Errors: 1` separately. The record operation
is callable again for reconciliation, including after an uncertain feedback
commit. Timeout expiry also records feedback after its task transaction commits.
The owned timeout worker reconciles a bounded batch of unfinished iterations
from durable terminal tasks before each expiry sweep. This repairs missed
feedback without replaying task execution, including after restart. Recovery
failures do not prevent expiry; worker status reports feedback failures,
recovered iterations, and recovery failures separately. The full Rust loop
scheduler and standalone authenticated startup remain unfinished. Billing
remains responsible for cost accounting; this hook does not invent a task cost.

### Daily loop budgets

The owned Rust timeout worker also performs bounded daily maintenance for its
configured tenant. Running and budget-exhausted loops reset each daily counter
only when that counter's timestamp belongs to an earlier UTC day. A
budget-exhausted loop resumes when its cost day rolls over; explicitly paused
and stopped loops remain unchanged. Lifetime counters and carried state are
preserved. Row locks with skip-locked selection allow concurrent workers
without applying a second reset. Worker status exposes `loops_reset` and
`loop_maintenance_failed`; maintenance errors do not stop execution expiry.

This maintenance does not itself dispatch new loop iterations. The native
`loop_dispatch::dispatch` operation now checks due time, daily iteration and
cost limits, and user billing limits; resolves the persona prompt; carries loop
state into a routed task; and applies the configured budget downgrade threshold.
Task creation, the linked iteration, and counter advancement commit together
under a loop row lock. Workspace ownership is checked again against PostgreSQL.
Publication occurs only after a confirmed commit, and publication failure does
not roll back the task. Stable task/iteration IDs support reconciliation after
an unknown commit.

The owned Rust loop worker now polls this dispatch operation for a supplied
authorized workspace. Polls use bounded pages and retain a cursor between ticks
so a denied loop cannot monopolize the first page. Each dispatch rechecks due
time and ownership under its lock; competing pollers cannot bypass the daily
cap. Publication failures are counted separately from dispatch failures.
An uncertain commit stops the worker and preserves the loop, iteration, and
task IDs in status for reconciliation. Shutdown interrupts interval waits and
joins any in-flight poll.

The shared Rust runtime now owns these workers through its loop services.
Its startup/control-plane method checks task-write and workspace permissions,
rejects duplicate starts, and dispatches committed tasks through the same
persona-scoped worker registry and generic publisher used by HTTP creation.
Notification counts and failures remain separate from publication failures.
Explicit stop/shutdown joins workers; dropping the runtime also stops them.
The caller must revoke the persistent scheduling grant by stopping its worker
when authorization is revoked.

The standalone executable still needs authenticated startup and tenant
maintenance/recovery service wiring before the Python loop manager can be
retired. Billing lookup errors fail closed; a missing user is denied.
Dispatch and budget-pause audit records are persisted as described below.

### Interrupted loop iterations

The tenant maintenance worker closes unfinished iterations older than ten
minutes when no task was linked, the task is missing from that tenant, or the
task was cancelled (or has another unsupported status). It records a diagnostic
on the iteration without changing the task, loop state, counters, or costs.
Pending, queued, and running tasks remain active; completed and failed tasks
use normal result reconciliation. Iterations exactly ten minutes old are left
alone until a later poll.

Recovery runs in bounded transactions, skips rows locked by another worker,
and reports counts only after commit. It can safely run again after restart
because completed iterations no longer qualify. Worker status exposes
orphan_iterations_recovered and orphan_recovery_failed separately. An orphan
recovery failure does not prevent the execution-timeout sweep.

### Loop decision audit

Native loop dispatch writes to the existing autonomous_decisions table inside
the task/iteration transaction. The record includes trusted tenant/user context,
loop and iteration IDs, task ID, persona, and the resolved routing decision.
It starts with a pending outcome. A budget pause records the measured daily
spend, ceiling, and successful status change in the same transaction as the
pause, without creating a task.

Audit writes are required for these changes: an insert or commit failure rolls
back the state change and prevents publication. Re-polling an unchanged,
not-due or already budget-paused loop does not append another audit record.
Unlike the Python best-effort logger, this keeps the audit and committed action
consistent. Native completion, release, timeout, and queued-task cancellation settle pending
audit outcomes in their task transaction: completed becomes success, failed
becomes failed, and cancelled becomes skipped. Transient retries keep pending
outcomes until the task becomes terminal. Settlement matches both task and
tenant, preserves prior terminal outcomes, and leaves cost accounting unchanged.
An audit-update failure rolls back the associated task transition and suppresses
publication. Existing historical terminal tasks are not backfilled by this path.

### Runtime-owned tenant maintenance

The shared runtime can start one maintenance worker for the tenant in a
verified identity. Startup requires both automation:write and tasks:write
permission; it accepts no separate tenant override. Duplicate starts fail,
and invalid polling settings do not install a service. This worker owns
execution timeout sweeps, daily loop-budget resets, orphan recovery, and
completion-feedback reconciliation, using the runtime's shared publisher.

Maintenance status and explicit stop are available through the runtime's
service collection. Shutdown joins loop dispatchers before stopping
maintenance workers and interrupts their interval waits. The caller must
stop maintenance when its persistent automation grant is revoked.
The standalone executable does not yet start these authenticated services.

### Human loop control

The shared runtime serves GET and PUT at /v1/proactive/loops/{id}.
Reads require proactive:read; updates require proactive:write. Both resolve
the loop inside the verified tenant, with foreign and missing loops returning
the same 404 response. The response keeps the existing codebase_id field while
reading the migrated workspace_id database column.

PUT accepts status (running, paused, stopped), iteration_interval_seconds
(at least 30), max_iterations_per_day (1–10000), daily_cost_ceiling_cents
(nonnegative), and an object-valued state. Unknown fields, invalid types,
out-of-range values, and empty updates are rejected. Updates preserve lifetime
counters and accumulated costs. The database row lock serializes control
changes with dispatch; a committed pause prevents subsequent dispatches but
does not cancel tasks already running. An uncertain commit returns the loop
ID for a subsequent read.

Loop creation and deletion are described below. These detail/control routes are wired
into the shared runtime; standalone authenticated startup remains unfinished.

### Loop listing and history

GET /v1/proactive/loops now lists the verified tenant's loops, with optional
status and persona_slug filters. GET /v1/proactive/loops/{id}/iterations
returns history only after verifying that the parent loop belongs to that
tenant. Both routes require proactive:read and accept limit (1–200, default 50)
and nonnegative offset. Ordering includes an ID tie-breaker for stable pages.
Duplicate, unknown, or invalid query parameters are rejected.

Listings share the detail response projection and hide internal reset
timestamps. History normalizes non-object state snapshots to empty objects,
matching the existing response model. Responses larger than one MiB return
413 so callers can request a smaller page; they are never silently truncated.

### Loop creation and deletion

POST /v1/proactive/loops creates a running loop with verified tenant and user
ownership. It requires proactive:write, tasks:write, and workspace write access.
The request must name an authorized workspace through workspace_id or the
existing codebase_id field; conflicting aliases are rejected. Workspace
ownership and persona visibility are checked again under database locks before
insertion. Owned tenant profiles and shared built-in profiles are accepted.
The default interval, daily iteration cap, and daily cost ceiling remain
300 seconds, 100 iterations, and 500 cents.

Creation accepts the same bounded settings and object state as updates,
plus persona_slug. Tenant/user IDs, initial status, and unknown fields cannot
be supplied by the caller. A confirmed creation returns 201 and Location.
An uncertain commit returns its generated loop ID for reconciliation.

DELETE /v1/proactive/loops/{id} requires proactive:delete and deletes only a
loop in the verified tenant. Iteration history is removed by the foreign-key
cascade; dispatched tasks and audit records remain. Missing and foreign loops
both return 404. A confirmed deletion returns 204. Neither creation nor deletion
starts or stops the workspace's polling service itself; runtime startup owns
that service. These routes complete the shared runtime's loop CRUD surface,
while standalone authenticated startup and Python retirement remain unfinished.

### Audit history API

GET /v1/proactive/decisions requires decisions:read and lists only records
belonging to the verified tenant. It supports source, decision_type, and outcome
filters, plus limit (1–200, default 50) and nonnegative offset. Results sort by
created_at descending with an ID tie-breaker, and retain the recorded context,
task reference, outcome, and costs.

Queries bind filter values as data. Unknown or repeated parameters and invalid
bounds are rejected. The route is read-only and sends no-store responses.
Combined pages larger than one MiB return 413, allowing a smaller page request
without silently omitting records. This route is connected to the shared Rust
runtime; it does not activate the standalone executable's application routes.
