# Task progress across Project Bus

An operator opens a running task while several agents work in the same project.
They need to know what this task has done, whether it needs help and where to
read its result. A connected workspace feed alone answers none of those questions.
The first release covers the authenticated task views in React, SwiftUI and WinUI.

## Acceptance scenarios

1. Open task A and run task B in the same workspace. A shows only its own
   steps, tool names and output signals. A session shared by both tasks never
   substitutes for a task ID. A tool error is activity, not a terminal decision.
2. Open a completed task with a recorded result and a failed task with an error.
   The saved outcome remains readable with or without activity or session history.
3. Interrupt the stream, reopen the task and replay the same events. The
   latest three distinct signals appear newest first. No counters inflate,
   no work is submitted and a missing stream does not mean the task failed.
4. Switch task, workspace or account. Stop the previous subscription and
   discard late frames. Deny foreign workspaces and stop delivery on revocation.

## Implementation and evidence

| Work item | Owning code and decision | Independent check |
| --- | --- | --- |
| 1. Trace durable input | Keep the existing worker lease and tenant checks in `rust-api/src/postgres/task_output.rs`. Reuse task rows and ordered output chunks. No new table, writer or backfill. | Replay a stored structured chunk through PostgreSQL and native SSE. |
| 2. Bind events to a task | In `rust-api/src/postgres/workspace_stream.rs` bind object frames to the authorized workspace and current database task. Override conflicting payload IDs. Keep the local agent proxy workspace-only. | Exercise structured, raw, terminal and forged-ID cases. Keep all 30 frozen formatter cases passing. |
| 3. Render activity | In `ui/web`, `ui/swift` and `ui/windows` require the selected task ID and reject a conflicting workspace. Show only summary labels. Use the shared cases in [task-activity.json](../../ui/task-activity.json). | Check the same wire data and expected summaries in each client. Ignore reasoning, inputs, output bodies and session-only events. |
| 4. Recover and inspect | Keep the task record authoritative. React reconnects via its workspace watcher. Swift offers Reconnect and Windows offers Refresh. Retain existing task actions, history and errors. | Test collapse, replay, mixed tasks and missing activity. Inspect the three native and web detail layouts at narrow widths. |
| 5. Verify rollout | Release the additive API change before the clients. Older clients can ignore extra fields. New clients on older servers omit unattributed frames. | Confirm the serving revision, worker, tenant, workspace, task/run IDs and observed result on a bounded test project before widening deployment. |

## Wire contract and boundaries

Use the authenticated `GET /v1/agent/workspaces/{id}/events` stream with
`Accept: text/event-stream`. Keep credentials in headers. No query, request
body or Last-Event-ID is supported. The server rechecks identity, workspace
membership and read permissions before delivery. Client filters are for display.
Keep per-task cursors on the server. A reconnect replays the workspace.

| Signal | Summary |
| --- | --- |
| `tool` with tool, or `part.tool` with tool_name | Tool name, capped at 64 characters, with a failure indicator on error |
| `status` with step_start or step_finish, or `part.step-start` and `part.step-finish` | Step started or finished |
| `message` with content, `text` with content or `part.text` with text or delta | Output received |
| `message` with error type or a status update | Error reported or status changed |

Open one subscription per expanded detail. Do not subscribe per queue row.
Keep the existing 15-minute stream lifetime and bounded task discovery.
The summary is a view of recent signals and cannot establish completion,
elapsed time, worker health or exactly-once event delivery.

## Task action history in the native API

An authenticated `GET /v1/agent/tasks/{task_id}/actions?since=0` reads the
same tenant-owned task and ordered chunks as `/output` under `tasks:read`.
This endpoint is read-only. Its summaries omit arguments, output bodies and
reasoning. The existing `/output` response includes the same `actions` and
`action_count` fields so WinUI can fetch replay and actions together.

Each summary carries `action_id`, `output_cursor`, `type` and `status`, with
`tool_name` for tools and a timestamp when available. Identities are local to
the task. The projection prefers a call ID, then a part ID, then the chunk
cursor and line index. A later update to the same ID replaces the earlier
status. Project Bus includes these IDs on individual durable action frames.

Pass `next_cursor` as `since` while `has_more` is true, including when a page
has no actions. `action_count` counts unique actions on that page. The
`/actions` total is available for a complete first page and null otherwise.
Merge by ID across pages. Adding page counts can double-count a tool that
starts on one page and finishes on another. The legacy `/output` total retains
its cursor semantics. These counts describe recorded output only.

## Verification and recovery

Run from the repository root unless a working directory is given.

```sh
cargo test --manifest-path rust-api/Cargo.toml --locked --offline --lib postgres::workspace_stream::tests
cargo test --manifest-path rust-api/Cargo.toml --locked --offline --lib workspace_events::actions::tests
cargo test --manifest-path rust-api/Cargo.toml --locked --offline --test workspace_events
cargo test --manifest-path rust-api/Cargo.toml --locked --offline --test postgres_wire native_runtime_over_tcp_rechecks_tenant_ownership -- --ignored --exact
dotnet run --project ui/windows/A2AMonitor/ContractTests
cd ui/web
npm test -- --config jest.tasks-resilience.config.cjs --runInBand
```

The PostgreSQL check needs Docker, the local postgres:16-alpine image and OPA.
It runs against a disposable database and a synthetic identity.
On Apple hosts generate the project from `ui/swift/A2AMonitor/project.yml`
and run the A2AMonitorTests unit bundle. On Windows build the WinUI project
and run the existing [task grid smoke check](../../ui/windows/A2AMonitor/ContractTests/TaskGrid.Smoke.ps1).
For live acceptance, use two authorized tasks with distinguishable tool names.
Observe a reconnect and a final result on each client. Record identifiers,
versions and pass/fail outcomes without recording credentials or raw output.

If attribution fails, stop the rollout and revert the affected display
change. If the server projection is faulty, roll back the serving revision.
No data rewrite, task retry or queue reset is needed.
