# Rust API and agent protocol boundary

The migration should reuse CodeTether's existing agent execution protocols.
Replacing Python is not a reason to introduce another agent session client.

## Existing contracts verified in source

| Responsibility | Existing contract | Source in the agent repository |
| --- | --- | --- |
| Interoperable agent requests | A2A JSON-RPC: `message/send`, `message/stream`, `tasks/get`, `tasks/cancel` | `crates/codetether-a2a-http/src/server/rpc.rs` |
| Claimed worker execution | Task envelope carries `prompt`, `agent_type`, workspace identity, and `metadata.resume_session_id` | `crates/codetether-a2a-worker-core/src/task_config/task_context.rs` |
| Resume and session creation | Worker loads the requested session, or resolves a context through its session loader | `crates/codetether-a2a-worker-core/src/preparation/session/load.rs` |
| Workspace and execution preparation | Worker resolves workspace, attaches claim provenance, applies model and agent, prepares Git | `crates/codetether-a2a-worker-core/src/preparation/session/prepare.rs` |
| A2A session ownership | Agent resolves, saves, and executes its own session | `crates/codetether-native-a2a/src/session.rs` |

These paths were inspected at agent checkout `7b258ef847bbca1a888a886c5a4527bc9e63764c`.
Source inspection establishes available contracts, not an end-to-end deployment
or passing runtime interoperability test.

## Migration direction

Use the existing durable task/worker contract for dashboard-initiated execution
and resume. Locality should determine which registered worker can execute the
task, rather than give the API responsibility for creating the agent's session
and submitting its first prompt through separate `/session` calls. Keep A2A
requests on the existing A2A contract and MCP requests on the MCP tool contract.
Neither is a substitute for a durable task claim or its authorization checks.

The Rust API already prepares resume task metadata, persists a pending task,
and publishes through the scoped worker SSE registry. Continue connecting that
path to authenticated registration, claims, persistence, and the UI. A queued
SSE event is not acknowledgement, execution, or completion.

The unconnected `LocalAgent::create_session` and `LocalAgent::prompt` helpers
introduced during migration have been removed. Existing local history and
resume compatibility code remains pending actual replacement of its callers;
do not expand it into a new on-demand session orchestration subsystem.

## Gaps that must be closed before cutover

- Development startup must register a local worker and workspace before using
  the task path; absent assignment must produce an explicit unavailable result,
  not silently create a different communication path.
- The worker's ordinary resume loader currently falls back to context resolution
  when loading the requested session fails. Strict resume must not claim to have
  continued the original session in that case. The verified Forgejo author
  protocol has stronger rules; do not forge its verification metadata to obtain
  them for ordinary dashboard requests.
- Verify routing reaches a worker that owns the requested session. A shared
  workspace alone does not demonstrate access to every worker's local sessions.
- Exercise registration, task commit, claim, original-session execution, message
  synchronization, cancellation, and UI-visible result through the real worker.
  Negative tests must cover foreign tenants, unavailable sessions, disconnected
  workers, duplicate delivery, and ambiguous writes.
- Production TLS/identity verification and PostgreSQL transport remain unresolved
  under the no-third-party-library requirement. The Rust API is not yet a
  replacement for the live Python server.

Delete each superseded Python implementation and its unused dependencies with
its verified caller cutover. Preserve data and required behavior; do not retain
Python as an indefinite fallback after a completed replacement.

## Current released standards

The [protocol upgrade plan](protocol-upgrade-plan.md) records the checked A2A
1.0 and MCP 2026-07-28 targets. A2A's existing context rejection rule addresses
silent replacement at the public protocol boundary; implement that behavior
before designing an additional public continuation protocol. Existing agent
method names in the table above describe inspected code, not the target 1.0
wire interface.
