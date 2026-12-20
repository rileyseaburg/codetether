# Durable Forgejo intake and recovery

## Native intake

Send repository and instance hooks to the Rust API's `POST /v1/webhooks/forgejo`.
The retired Python endpoint returns 410. Configure signed-hook repositories in
`CODETETHER_FORGEJO_WEBHOOK_FILE` and native issue processing in
`CODETETHER_FORGEJO_PUBLICATION_FILE`. Repository, tenant, workspace, worker and
model routing come from operator configuration, not webhook payloads.

Successful accepted intake means a PostgreSQL receipt committed, not that
repository work finished. The response reports `accepted`, `duplicate` and
`reason`. Native issue receipts live in `forgejo_issue_inbox`; review and status
receipts have separate native tables. The owned native worker processes the
receipt through planning, preparation and execution. Storage and authorization
failures do not count as acceptance. Receipt replay does not replace stored
intent or routing.

The legacy `forgejo_webhook_inbox` remains separate. Its Python drain still
handles existing records while that remaining implementation is migrated.
Do not copy records between queues or delete audit rows to force a replay.

## Recovering an orphan legacy claim

The native recovery command handles named `forgejo_webhook_deliveries` records.
It reads current Forgejo state through the configured gateway, requires an open,
actionable issue or comment, and refuses existing local tasks, remote agent
tasks, or inbox receipts for the issue. The API authorizes the caller against
the enrolled tenant and workspace. Issue enrollment is required; review or
status enrollment alone does not grant recovery routing.

Run against an already running Rust API, using a valid caller token in a file:

```bash
# Read-only eligibility check; no task, receipt or provider comment is created.
cargo run --manifest-path rust-api/Cargo.toml --locked --offline \
  --bin codetether-forgejo-recover -- \
  'riley/spotlessbinco#5863:issues:body' \
  --address 127.0.0.1:8003 --token-file /path/to/caller.jwt

# Commit an eligible delivery into native intake.
cargo run --manifest-path rust-api/Cargo.toml --locked --offline \
  --bin codetether-forgejo-recover -- \
  'riley/spotlessbinco#5863:issues:body' \
  --address 127.0.0.1:8003 --token-file /path/to/caller.jwt --enqueue
```

Use the actual API port printed by local startup. With an installed binary,
invoke `codetether-forgejo-recover` directly. The command uses loopback HTTP and
does not read database credentials, launch workers, or print its token. The
corresponding authenticated API is `POST /v1/agent/forgejo/legacy-recovery` with
`delivery_key` and optional Boolean `enqueue`; omission means dry run.

The JSON result contains `eligible`, `queued`, `reason` and `delivery_key`.
Only `queued: true` confirms a new committed native receipt. A later invocation
normally reports `existing-native-receipt`. Enqueue can lead to repository
changes when the native issue worker processes that receipt. The old audit row
is preserved. If an enqueue request times out, run the dry check before retrying:
the commit may have succeeded despite a lost response.

Recovery rechecks the local snapshot after provider reads and under bounded
write-excluding locks before commit. These broad locks are for explicit orphan
recovery, not periodic queue draining. Concurrent changes or authorization loss
cause failure rather than admission based on stale evidence.

## Verification and remaining migration

`scripts/verify_duplicate_delivery.sh` exercises native issue receipt
arbitration against a disposable PostgreSQL container. Native recovery tests
cover provider identity, stale snapshots, authorization, competing writes,
rollback and replay. These tests use local provider fixtures; they do not prove
a deployed agent has completed repository work.

Legacy inbox draining and remaining Temporal workflows are still migration
work. Existing legacy records can be inspected in `forgejo_webhook_inbox` using
`delivery_id`, `state`, `native_task_id`, `attempts` and `error_code`. Avoid
exporting private `context` or `plan` data into general logs.

### Automatic transfer of untouched legacy queues

Set `legacy_inbox_api_base` in `CODETETHER_FORGEJO_PUBLICATION_FILE` to the
original stored Forgejo API base (for example `https://forge.example/api/v1`).
This setting is separate from review recovery's `recovery_api_base`. Transfer is
restricted to configured `issue_repositories` and their tenant, workspace,
worker, and model; no destination is inferred from the old receipt.

On each worker tick, Rust scans up to eight legacy issue groups, advances a
numeric cursor, and transfers complete untouched queues before consuming native
receipts. The worker rechecks its pinned service identity and workspace policy.
Receipt order and source snapshots are preserved. Attempted, mixed, or oversized
queues are retained and reported as requiring reconciliation; they are not reset.
The Python legacy drain remains necessary for those queues. Disabling this
setting stops discovery but does not undo committed transfers.

The retired Python receipt-writing function and delivery-claim module have been
removed. Recovery tools must use the native API/CLI above; the remaining Python
inbox module only supports draining already-persisted legacy work.

### Legacy callbacks cancelling native review owners

The temporary Temporal callback bridge now requests native cancellation through
`POST /v1/agent/forgejo/review-owner/cancel`. Configure the Python worker with
`CODETETHER_NATIVE_API_URL` (default `http://127.0.0.1:8003`, loopback HTTP only)
and `CODETETHER_NATIVE_API_TOKEN_FILE` containing a bearer credential authorized
for the task's tenant and workspace. The bridge reads the credential on each
attempt and forwards the saved owner ID, PR/head, workspace, tenant and review
attempt. It does not signal a legacy review workflow or directly change native
review status in PostgreSQL.

HTTP 202 means cancellation is requested but a running chunk has not yet
acknowledged termination. Its task and lease stay running; the response has
`cancellation_committed: false`. Queued chunks are cancelled immediately. The
owner remains nonterminal, with a durable cancellation marker that blocks new
review publication and resumes cancellation after a restart. Repeating the
request reuses the execution-generation cancellation intent.

After all running chunks acknowledge (or report terminal completion), retrying
returns HTTP 200 with `cancellation_committed: true`. The existing
`affected_tasks` and `notifications_delivered` fields remain unchanged. The
Temporal bridge retries 202 responses instead of accepting them as completion.
Workers remain responsible for stopping their execution before acknowledging;
the server cannot independently prove remote process termination. Authorization,
stale-attempt and transport failures leave the callback unconfirmed; no legacy
mutation is used as fallback.

Legacy execution-task callbacks now use
`POST /v1/agent/forgejo/legacy-task/cancel` with the same native API URL and token
file. Rust verifies tenant/workspace access, the saved legacy task scope and the
ownership-transfer ledger. Unclaimed cancellation returns HTTP 200 with
`cancellation_complete: true`. A running task returns HTTP 202 while its worker
acknowledgment is pending; the callback retries rather than reporting success.
The Python direct SQL cancellation helper has been removed. Worker discovery
and acknowledgment support is required to complete running cancellations.
