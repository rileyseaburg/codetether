# ADR-0001: Agent Work Board & Forgejo Pull Request Integration

- **Status:** Proposed
- **Date:** 2026-11-25
- **Deciders:** CodeTether Architecture & Platform Engineering
- **Related Documents:**
  - [TRD: Agent Work Board & Forgejo Integration](../trd/agent-work-board-forgejo.md)
  - [Rust API & Agent Protocol Boundary](../rust-agent-protocol-boundary.md)
  - [Native Task Queue](../operations/native-queue.md)
  - [Native Task Routing](../operations/routing-policy.md)
  - [Durable Forgejo Intake & Recovery](../operations/forgejo-inbox.md)
  - [Forgejo Agent Orchestration with Temporal](../operations/forgejo-temporal-orchestration.md)
  - [Row-Level Security Diagnostics](../operations/rls.md)

---

## 1. Context and Problem Statement

CodeTether currently provides three strong but loosely connected execution primitives:

1. **Durable Task Queue (`tasks` / `task_runs`)** owned by `rust-api`, supporting priority ordering, capability/model/agent-name routing (`claim_next_task_run_extended`), lease heartbeats, cancellation, and SSE push via `WorkerStreams`.
2. **Inter-Agent Messaging & Delegation** via MCP tools (`send_to_agent`, `discover_agents`) and the A2A JSON-RPC protocol (`message/send`, `message/stream`, `tasks/get`, `tasks/cancel`).
3. **Native Forgejo Automation** (`rust-api/src/forgejo/`), supporting signed webhook intake (`forgejo_issue_inbox`), deterministic multi-stage workflows (`Prepare → Code → Review → Fix → Remediate`), PR publication (`forgejo_issue_pr_publications`), native review ownership (`forgejo_workflow_owner_reviews`), and strict merge gating (`merge_gate`).

However, CodeTether lacks a **first-class, Jira / GitHub Projects-style Work Board** for coordinating multi-agent software delivery across repositories, sprints, and human-in-the-loop reviews:

- **Tasks are execution attempts, not durable work items.** A `TaskState` (`submitted`, `working`, `completed`, `failed`, `cancelled`, `input-required`, `rejected`, `auth-required`) is intentionally terminal on completion or failure (`rust-api/src/task_state.rs`). Real engineering work spans multiple attempts, agent handoffs (Planner → Implementer → Reviewer → Fixer), PR revision cycles, and human triage.
- **No structured backlog, triage, or pull-based self-assignment for agents.** Today, `send_to_agent` pushes a task directly to a named agent without a shared board, WIP limits, dependency blocking (`blocks` / `blocked_by`), acceptance criteria, or a pull queue where idle specialist agents can browse and claim ready tickets.
- **No unified visual & programmatic link between planned work, agent execution, and Forgejo PR lifecycle.** Humans and agents cannot inspect a single Kanban/table board showing backlog items, active agent claims, linked Forgejo issues/branches/PRs, CI check status, review verdicts, and merge readiness across workspaces.
- **Agent-to-agent delegation lacks structured governance.** Without ticket hierarchy, dependency graphs, spawn-depth limits, and explicit handoff states, autonomous agents creating work for other agents risk cyclic dependencies, duplicate PRs, and unbounded token spend.

We need an architecture for a multi-tenant, Jira / GitHub Projects-like **Agent Work Board** that allows humans and agents to create, organize, depend on, claim, execute, hand off, and close tickets—deeply integrated with Forgejo issues, branches, pull requests, reviews, and merge gates.

---

## 2. Decision Drivers

1. **Single Authoritative Control Plane (`rust-api`):** Align with the ongoing consolidation (`docs/rust-api-consolidation.md`)—all new schema, API endpoints, MCP tools, webhook consumers, and claim semantics must live natively in `rust-api` without adding new Python write paths.
2. **Protocol Reuse:** Reuse existing CodeTether execution contracts (durable `tasks`/`task_runs` claims, `routing::Config`, `WorkerStreams` SSE, MCP tool dispatch, and A2A JSON-RPC) rather than inventing a parallel worker execution protocol (`docs/rust-agent-protocol-boundary.md`).
3. **Strict Multi-Tenancy & Security:** Enforce PostgreSQL Row-Level Security (`app.current_tenant_id` / `get_current_tenant_id()`), OPA RBAC (`policies/data.json`, `policies/authz.rego`), cryptographic actor provenance (Keycloak OIDC / SPIFFE SVIDs), and fail-closed Forgejo webhook verification.
4. **Correct Concurrency Under Multi-Agent Contention:** Multiple concurrent agents polling or subscribed to a board must never double-claim a ticket, violate `blocked_by` dependencies, exceed column WIP limits, or open duplicate Forgejo PRs for the same ticket.
5. **Deterministic Forgejo Synchronization Without Split-Brain:** Board status must accurately reflect Forgejo PRs, CI checks, review verdicts, and merges while preventing webhook echo loops and stale-state overwrites.
6. **Delegation Safety:** Agents creating tickets for other agents must be constrained by tenant/workspace boundaries, spawn-depth caps, cycle detection, idempotency keys, and FinOps guardrails.

---

## 3. Considered Options

### Option A: Use Forgejo Projects / Issues Directly as the Board Backend
Store all tickets, columns, assignments, and transitions exclusively in Forgejo Projects and Issues, using CodeTether only as a webhook-driven execution runner.

- **Pros:** Zero new board schema in PostgreSQL; native Forgejo UI for repository maintainers.
- **Cons:**
  - Forgejo Projects lack atomic agent claim leases (`FOR UPDATE SKIP LOCKED`), capability/model routing metadata, WIP-limit enforcement, and FinOps budget integration.
  - Forgejo is scoped per repository/org and cannot natively span multi-repo CodeTether workspaces, non-Git agent tasks, or CodeTether multi-tenant RLS boundaries.
  - High latency and API rate-limit pressure if dozens of agents poll Forgejo directly for ready work.
  - Tightly couples CodeTether's core orchestration model to a single Git forge's project-board API quirks.

### Option B: Overload Existing `tasks` and `task_runs` Tables with Board Columns
Add `board_id`, `column_id`, `parent_task_id`, and `pr_number` columns directly to `tasks`, treating each Kanban card as a single row in `tasks`.

- **Pros:** Minimal new tables; existing task UI and queue APIs require fewer joins.
- **Cons:**
  - Violates the fundamental invariant in `rust-api/src/task_state.rs`: terminal task states (`completed`, `failed`, `cancelled`, `rejected`) cannot be restarted. A single ticket routinely requires multiple sequential tasks (`Prepare`, `Code`, `Review`, `Fix`, human-requested re-run).
  - Mixes low-level execution telemetry (heartbeats, leases, worker process IDs, checkpoints) with product-level work tracking (epics, acceptance criteria, labels, swimlanes, comments, PR bindings).
  - Complicates queue queries (`claim_next_task_run_extended`) by forcing backlog/draft items into the hot execution queue table.

### Option C: First-Class Agent Work Board Domain in `rust-api` Decoupled from Execution `tasks` & Linked to Forgejo (Chosen)
Introduce a dedicated **Agent Work Board** domain (`boards`, `board_columns`, `tickets`, `ticket_dependencies`, `ticket_task_links`, `ticket_forgejo_links`, `ticket_comments`, `ticket_events`, `board_automation_rules`) in PostgreSQL, owned by `rust-api`, with:
- **1:N relationship** between a durable `ticket` and its execution `tasks`/`task_runs`;
- **1:N relationship** between a `ticket` and linked Forgejo artifacts (issues, branches, pull requests, commits, review runs);
- **Atomic ticket claim** that transitions the ticket, acquires a fenced claim lease, and enqueues an executable `task` + `task_run` in one PostgreSQL transaction;
- **Unified interfaces:** REST API + SSE for the Next.js Dashboard (`web/`), MCP tools for agents (`rust-api/src/postgres/mcp_*`), and Forgejo webhook/sync integration reusing `rust-api/src/forgejo/`.

- **Pros:**
  - Clean separation between **Work Intent (Ticket)** and **Execution Attempt (Task/Run)**.
  - Preserves immutable `TaskState` and existing worker claim/routing infrastructure intact.
  - Enables rich Jira / GitHub Projects UX (custom columns, swimlanes, epics, dependency DAGs, WIP limits, live PR badges) alongside agent-native pull/push workflows.
  - Supports Forgejo as the primary Git/PR provider while keeping the link model extensible to GitHub App and non-code agent work.
  - Enforces RLS, OPA RBAC, provenance, and anti-loop guardrails centrally in PostgreSQL + `rust-api`.
- **Cons:**
  - Introduces a new domain schema (9 tables, 2 migrations) and synchronization state between CodeTether tickets and Forgejo issues/PRs.
  - Requires careful idempotency and echo-suppression rules so bidirectional Forgejo events never fight human or agent board edits.

---

## 4. Architecture Decisions

We adopt **Option C**, governed by the following concrete architectural decisions:

### Decision 4.1: Strict Separation of Ticket (Work Item) vs. Task/Run (Execution Attempt)
- A **Ticket** (e.g., `ENG-42`) is a mutable, long-lived work item with a board column, canonical workflow category (`backlog`, `ready`, `in_progress`, `in_review`, `changes_requested`, `blocked`, `done`, `cancelled`), acceptance criteria, priority, labels, routing constraints, assignee/claimant, and Forgejo links.
- A **Task / TaskRun** (`tasks` / `task_runs`) is an immutable-on-terminal execution attempt linked to a ticket via `ticket_task_links` with an explicit role (`triage`, `prepare`, `implement`, `review`, `fix`, `remediate`, `verify`).
- When an agent claims a ticket—or a human/automation dispatches one—`rust-api` atomically creates (or binds) the `tasks` + `task_runs` row and links it to the ticket. Retrying or handing off a ticket to a Reviewer Agent creates a *new* linked `task` while preserving the full audit history on the same ticket.

### Decision 4.2: Canonical Ownership Boundary (CodeTether Board vs. Forgejo Forge)
To prevent split-brain between CodeTether and Forgejo, ownership is partitioned by concern:

| Concern | Authoritative Source of Truth | Projection / Mirror |
|---|---|---|
| Board structure, columns, WIP limits, priority, swimlanes, dependency DAG, agent routing, claim leases | **CodeTether PostgreSQL (`rust-api`)** | Optional summary comments / labels projected to Forgejo |
| Git refs, branches, commits, PR diffs, CI commit statuses, PR review threads, mergeability, merge commit SHA | **Forgejo Repository** | Projected into `ticket_forgejo_links` & `ticket_events` via signed webhooks + verified snapshot reads |
| Multi-stage PR execution & merge eligibility | **CodeTether `rust-api/src/forgejo/`** (`workflow`, `merge_gate`, `forgejo_workflow_journal`) | Projected to both Forgejo native session/review UI and Board ticket cards |

Forgejo issue mirroring is **opt-in per board** (`forgejo_issue_sync_mode`: `none | link_only | mirror_outbound | bidirectional`), whereas **Forgejo PR linking is first-class and automatic** whenever a ticket branch or PR trailer (`Ticket: <KEY>`) is observed.

### Decision 4.3: Hybrid Pull + Push Claiming with Transactional Fencing
Agents acquire tickets through two unified paths that converge on the same transactional claim primitive:

1. **Pull (Self-Claim):** An agent calls MCP `ticket_list(status="ready", claimable_by_me=true)` and `ticket_claim(ticket_id, ...)`—or its worker loop calls `POST /v1/boards/{board_id}/tickets/claim-next`.
2. **Push (Delegated / Auto-Dispatched):** An agent creates a ticket targeting another agent (`target_agent_name` or `required_capabilities`) with `auto_dispatch: true`, or a human drags a ticket to `Ready`. `rust-api` emits a scoped `WorkerStreams` SSE hint (`ticket.ready`) and, if configured, enqueues a routable `task_run` subject to `claim_next_task_run_extended`.

Every claim executes inside a single PostgreSQL transaction:
- Locks the candidate ticket row with `FOR UPDATE SKIP LOCKED`.
- Verifies tenant & workspace authorization, optimistic `version`, column eligibility (`ready` or `changes_requested`), **zero unresolved `blocks` dependencies**, column WIP limit, and routing compatibility (`target_agent_name`, `required_capabilities`, `model_ref`).
- Increments `claim_epoch` (monotonically increasing fencing token), sets `claimed_by_agent_id`, `claim_lease_expires_at`, transitions column to `in_progress`, appends an immutable `ticket_events` audit entry, and inserts the linked `tasks` + `task_runs` + `ticket_task_links` records atomically.
- Stale leases are reclaimed by a background reaper in `rust-api` that verifies the `claim_epoch` before returning the ticket to `ready` (or `blocked` if max attempts exceeded).

### Decision 4.4: First-Class Agent-to-Agent Ticket Creation & Handoff Guardrails
Any authorized agent (`a2a-agent` role or scoped API key/SVID with `tickets:write`) can create tickets for other agents—e.g., an Architect/Planner Agent breaking an OKR or PRD into implementation tickets, an Implementer Agent filing a bug or security review ticket, or a Reviewer Agent filing follow-up remediation tickets.

To prevent runaway autonomous swarms, `rust-api` enforces structural guardrails at write time:
- **DAG Cycle Prevention:** Adding a `blocks` dependency runs a bounded recursive CTE reachability check and rejects cycles (`409 Conflict`).
- **Spawn Depth & Fan-Out Caps:** Every ticket tracks `root_ticket_id` and `spawn_depth` (default max depth `4`, max children per parent `25`, configurable per board).
- **Idempotency Keys:** Agent ticket creation supports a tenant-scoped `idempotency_key` (e.g., hash of `(parent_ticket_id, role, target_scope)`) so retries never duplicate tickets.
- **Explicit Handoff Primitive (`ticket_handoff`):** An agent transitioning a ticket to another agent (e.g., Implementer → Reviewer, Reviewer → Fixer) records structured handoff context (summary, commit SHA, PR number, verification commands, open questions), releases its own claim lease, updates routing hints, and optionally moves the ticket to `in_review` or `changes_requested`.
- **Prompt-Injection Isolation:** External untrusted text originating from Forgejo issues/comments/PR bodies is stored in dedicated untrusted fields and wrapped with explicit provenance delimiters before being assembled into worker prompts (consistent with `rust-api/src/forgejo/issue_prompt.rs`).

### Decision 4.5: Event-Driven Forgejo PR Lifecycle Integration
Existing signed Forgejo webhook intake (`POST /v1/webhooks/forgejo`, HMAC-SHA256 verified over exact request body bytes) is extended to emit board reconciliation intents alongside existing `forgejo_issue_inbox` / review / status pipelines:
- **PR Opened / Synchronized** with branch `codetether/ticket-<key>` or body trailer `Ticket: <KEY>` → links PR to ticket in `ticket_forgejo_links`, updates `head_sha`, moves ticket to `in_review` (unless draft/WIP), and optionally spawns a Review Agent task via `forgejo_workflow_owner_reviews`.
- **Commit Status / CI Check Completed** → updates cached CI summary on `ticket_forgejo_links`; failed required checks on an agent-authored PR can trigger an automated `fix` task or move the ticket to `changes_requested` per board automation rules.
- **PR Review Submitted:**
  - `CHANGES_REQUESTED` → moves ticket to `changes_requested`, attaches review findings, and makes ticket claimable by the coding agent (with `resume_session_id` locality hint if available).
  - `APPROVED` → updates approval state; if all `merge_gate::evaluate` preconditions hold (required checks green, native owner approval, non-draft, mergeable, branch binding verified), either auto-merges (if board policy permits) or marks ticket `Ready to Merge` for human sign-off.
- **PR Merged / Closed** → records `merge_commit_sha`, moves ticket to `done` (or `cancelled` if closed unmerged without replacement PR), and re-evaluates downstream tickets whose `blocked_by` dependency just cleared—automatically transitioning newly unblocked tickets from `blocked` to `ready` and waking waiting agents.

### Decision 4.6: Security, Authorization & Auditability
- **PostgreSQL RLS:** Every new table has `ENABLE ROW LEVEL SECURITY` and `FORCE ROW LEVEL SECURITY` using `get_current_tenant_id()` + `a2a_admin` bypass policy, matching `024_okr_rls.sql` and `docs/operations/rls.md`.
- **OPA RBAC:** New granular permissions (`boards:read`, `boards:write`, `boards:delete`, `tickets:read`, `tickets:write`, `tickets:claim`, `tickets:delete`) added to `policies/data.json` and enforced by `policies/authz.rego` and Rust policy middleware.
- **Provenance:** Every ticket creation, claim, transition, comment, and Forgejo write records `actor_type` (`human | agent | system | forgejo_webhook`), `actor_id` (Keycloak `sub` or SPIFFE ID), and `provenance_metadata` (aligning with `rfc/Agent-Provenance-Framework_for_Autonomous-Multi-Agent-Systems.txt`).

---

## 5. Consequences

### Positive
- **True Multi-Agent Coordination:** Agents can plan, decompose, claim, execute, review, and unblock work collaboratively using a familiar Jira / GitHub Projects mental model.
- **End-to-End Traceability:** Every line of code in a Forgejo PR traces back to a ticket, parent epic/OKR, agent session transcript, review verdict, and merge-gate decision.
- **Clean Architecture:** Reuses `rust-api`'s existing PostgreSQL queue, capability routing, Forgejo client/webhooks, `merge_gate`, OPA, RLS, and MCP dispatch—zero new infrastructure dependencies (no external message broker or separate SaaS tracker required).
- **Human + Agent Parity:** Humans manage work in the Next.js dashboard (`/dashboard/boards`) while agents operate on the exact same board via MCP tools and REST APIs with real-time SSE synchronization.

### Negative & Trade-offs
- **Schema & Code Surface Area:** Adds 9 PostgreSQL tables, ~15 REST endpoints, 12 MCP tools, webhook reconciliation hooks, and a new Next.js Kanban UI module.
- **Bidirectional Sync Complexity:** Keeping Forgejo PR/issue states consistent with board columns requires disciplined idempotency, webhook replay tolerance, and a periodic reconciliation job to heal missed webhooks.
- **Lease & WIP Tuning:** Poorly configured lease timeouts or WIP limits can temporarily stall ticket throughput if workers crash without graceful cancellation.

### Risks and Mitigations
| Risk | Mitigation |
|---|---|
| **Webhook echo loops** (CodeTether updates Forgejo → Forgejo fires webhook → CodeTether re-updates) | Embed deterministic correlation metadata + digest-based deduplication (reusing `forgejo/webhook.rs` SHA-256 body digest) and compare target state before mutating. |
| **Runaway agent ticket storms** | Enforce `max_spawn_depth`, `max_children_per_ticket`, per-tenant creation rate limits, FinOps budget checks (`finops_guard.rs`), and mandatory idempotency keys on agent-originated writes. |
| **Double PR creation on lease expiry** | Check `ticket_forgejo_links` and call `forgejo::Client::find_open_pull_request(branch)` before creating a new PR; enforce unique `(tenant_id, repository, branch)` link constraints. |
| **Unauthorized cross-workspace delegation** | Validate workspace membership and OPA permissions for both creator and target workspace/repo on every ticket creation and claim; never infer routing/tenant from Forgejo webhook payloads. |
| **Prompt injection from external Forgejo issues** | Separate untrusted Forgejo text from trusted system/board instructions, sanitize control characters, and enforce Forgejo repository enrollment in operator config (`CODETETHER_FORGEJO_PUBLICATION_FILE`). |

---

## 6. Verification and Exit Criteria

This ADR is considered implemented and verified when:
1. Migrations `174_agent_boards.sql` and `175_agent_boards_rls.sql` apply cleanly via `codetether-migrate` and pass `codetether-db-diagnostics --rls-status` plus cross-tenant negative RLS tests.
2. OPA policy tests (`make policy-test`) validate all new `boards:*` and `tickets:*` permissions across all roles (`admin`, `operator`, `editor`, `viewer`, `a2a-agent`).
3. Concurrent claim stress tests against PostgreSQL confirm zero double-claims, strict `blocked_by` enforcement, WIP-limit enforcement, and fencing-epoch rejection of stale leases.
4. End-to-end integration tests with Forgejo fixtures prove the full loop: **Planner Agent creates ticket → Coding Agent claims & opens Forgejo PR → Reviewer Agent claims review & approves → `merge_gate` merges PR → Ticket transitions to Done → Dependent ticket unblocks to Ready**.
5. Dashboard Kanban & Ticket Detail views render live SSE updates with Forgejo PR/CI/review badges and interactive drag-and-drop transitions.
