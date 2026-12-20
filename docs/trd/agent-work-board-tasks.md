# Agent Work Board — Task Breakdown & Dependency Graph

- **Date:** 2026-11-25
- **Source Specs:**
  - [ADR-0001: Agent Work Board & Forgejo Integration](../adr/0001-agent-work-board-and-forgejo-integration.md)
  - [TRD: Agent Work Board & Forgejo Integration](./agent-work-board-forgejo.md)
- **Feature Flag:** `CODETETHER_BOARDS_ENABLED` (default `false` until Wave 5 canary completes)
- **Global Engineering Constraints for Assigned Agents:**
  1. **`rust-api/` is strictly zero-third-party-dependencies** (`rust-api/src/lib.rs`). Use only `std` and existing crate helpers (`crate::json`, `crate::http`, `crate::postgres`, `crate::policy`, `crate::forgejo`).
  2. **No new Python write paths** in `a2a_server/`; all board persistence, REST endpoints, MCP tools, and Forgejo webhook handlers live in `rust-api/`.
  3. **Submodule workspace rule:** For `codetether-agent/` tasks (`BRD-14`), always run `cargo` commands from inside `codetether-agent/`.
  4. **Branch & PR convention:** `codetether/ticket-brd-<NN>` with PR body trailer `Ticket: BRD-<NN>`.

---

## 1. Dependency DAG

```mermaid
flowchart TD
    subgraph W0["Wave 0 · Foundation (Parallel)"]
        BRD01["BRD-01\nSQL Migrations & RLS"]
        BRD02["BRD-02\nOPA RBAC Policies"]
        BRD03["BRD-03\nPure Rust Board Domain"]
    end

    subgraph W1["Wave 1 · Core API (Parallel)"]
        BRD04["BRD-04\nBoards & Columns API"]
        BRD05["BRD-05\nTickets, DAG & Comments API"]
    end

    subgraph W2["Wave 2 · Claiming, SSE & Forgejo Model (Parallel)"]
        BRD06["BRD-06\nAtomic Claim, Handoff & Queue"]
        BRD07["BRD-07\nLease Reaper & Unblocker"]
        BRD08["BRD-08\nBoard SSE & Worker Wakeups"]
        BRD09["BRD-09\nForgejo Links & Correlation"]
    end

    subgraph W3["Wave 3 · MCP, Forgejo Automation & UI Shell (Parallel)"]
        BRD10["BRD-10\n13 MCP Board/Ticket Tools"]
        BRD11["BRD-11\nForgejo Webhooks & Rules"]
        BRD12["BRD-12\nOutbound Sync & Merge Gate"]
        BRD13["BRD-13\nWeb Client, SSE & Nav"]
    end

    subgraph W4["Wave 4 · Worker Runtime & Full UI (Parallel)"]
        BRD14["BRD-14\ncodetether-agent Pull Loop"]
        BRD15["BRD-15\nKanban Board UI"]
        BRD16["BRD-16\nTicket Detail, Table & Graph UI"]
    end

    subgraph W5["Wave 5 · Verification & Canary"]
        BRD17["BRD-17\nMetrics, Concurrency & RLS E2E"]
        BRD18["BRD-18\nUI E2E, Flag & Canary Runbook"]
    end

    BRD01 --> BRD04
    BRD02 --> BRD04
    BRD03 --> BRD04
    BRD01 --> BRD05
    BRD02 --> BRD05
    BRD03 --> BRD05

    BRD04 --> BRD06
    BRD05 --> BRD06
    BRD05 --> BRD07
    BRD06 --> BRD07
    BRD04 --> BRD08
    BRD05 --> BRD08
    BRD05 --> BRD09

    BRD04 --> BRD10
    BRD05 --> BRD10
    BRD06 --> BRD10
    BRD09 --> BRD10

    BRD06 --> BRD11
    BRD07 --> BRD11
    BRD09 --> BRD11
    BRD09 --> BRD12
    BRD11 --> BRD12

    BRD04 --> BRD13
    BRD05 --> BRD13
    BRD08 --> BRD13

    BRD06 --> BRD14
    BRD10 --> BRD14

    BRD13 --> BRD15
    BRD13 --> BRD16
    BRD09 --> BRD16

    BRD06 --> BRD17
    BRD07 --> BRD17
    BRD10 --> BRD17
    BRD11 --> BRD17
    BRD12 --> BRD17

    BRD14 --> BRD18
    BRD15 --> BRD18
    BRD16 --> BRD18
    BRD17 --> BRD18
```

---

## 2. Execution Waves & Agent Allocation Summary

| Wave | Tickets (Can Run in Parallel) | Target Agent Capabilities | Unblocks |
|---|---|---|---|
| **Wave 0** | `BRD-01`, `BRD-02`, `BRD-03` | `postgres`, `policy-security`, `rust-backend` | Wave 1 |
| **Wave 1** | `BRD-04`, `BRD-05` | `rust-backend` (2 agents, disjoint files) | Wave 2 |
| **Wave 2** | `BRD-06`, `BRD-08`, `BRD-09` → then `BRD-07` | `rust-backend`, `forgejo-integration` | Wave 3 |
| **Wave 3** | `BRD-10`, `BRD-11` → `BRD-12`, `BRD-13` | `rust-backend/mcp`, `forgejo-integration`, `frontend-web` | Wave 4 |
| **Wave 4** | `BRD-14`, `BRD-15`, `BRD-16` | `rust-agent-worker`, `frontend-web` (2 agents) | Wave 5 |
| **Wave 5** | `BRD-17` → `BRD-18` | `qa-e2e`, `rust-backend`, `frontend-web` | Release |

---

## 3. Detailed Agent-Ready Task Specifications

### Wave 0 — Foundation

---

#### `BRD-01`: PostgreSQL Schema & Forced RLS Migrations for Agent Work Boards
- **Priority:** `P0` | **Type:** `task` | **Blocked By:** `None`
- **Target Agent / Capabilities:** `rust-backend`, `postgres`, `persistent-workspace`
- **Scope:**
  - Create `rust-api/migrations/174_agent_boards.sql` with all 9 tables, constraints, and indexes specified in TRD §4.1 (`boards`, `board_columns`, `tickets`, `ticket_dependencies`, `ticket_task_links`, `ticket_forgejo_links`, `ticket_comments`, `ticket_events`, `board_automation_rules`).
  - Create `rust-api/migrations/175_agent_boards_rls.sql` enabling and forcing RLS (`ENABLE ROW LEVEL SECURITY` + `FORCE ROW LEVEL SECURITY`) on all 9 tables using `tenant_id = get_current_tenant_id()` (fail-closed, no null-tenant leakage) and `a2a_admin` bypass policies.
  - Register both migrations in the Rust migration runner (`rust-api/src/migrations/`) and extend `codetether-db-diagnostics --rls-status` to report RLS status for the new board tables.
- **Files:**
  - Create: `rust-api/migrations/174_agent_boards.sql`
  - Create: `rust-api/migrations/175_agent_boards_rls.sql`
  - Modify: `rust-api/src/migrations/` (migration index/embed), `rust-api/src/bin/` (`codetether-db-diagnostics`)
- **Acceptance Criteria:**
  - `codetether-migrate` applies `174` and `175` cleanly on both a fresh database and a database migrated through `173`.
  - Cross-tenant `SELECT`/`INSERT`/`UPDATE`/`DELETE` under non-admin role with mismatched `app.current_tenant_id` returns 0 rows / fails RLS `WITH CHECK`.
  - Unique constraints enforce `(tenant_id, key)`, `(tenant_id, ticket_key)`, `(tenant_id, board_id, idempotency_key)`, and `(tenant_id, repository, link_type, external_number)`.
- **Verification:**
  ```bash
  cargo test --manifest-path rust-api/Cargo.toml --locked --offline migration
  ```

---

#### `BRD-02`: OPA RBAC Permissions & Policy Middleware Route Rules
- **Priority:** `P0` | **Type:** `task` | **Blocked By:** `None`
- **Target Agent / Capabilities:** `policy-security`, `rust-backend`
- **Scope:**
  - Add 7 new permissions to `policies/data.json`: `boards:read`, `boards:write`, `boards:delete`, `tickets:read`, `tickets:write`, `tickets:claim`, `tickets:delete` across `admin`, `operator`, `editor`, `viewer`, and `a2a-agent` per TRD §7.1 (keeping inherited roles `a2a-admin`, `a2a-user`, `executive-vp`, `engineering-manager`, `ops-manager`, `line-manager` consistent).
  - Verify `policies/authz.rego` and `policies/api_keys.rego` enforce API key scopes and tenant isolation for `board` and `ticket` resource types.
  - Add Rego unit tests covering every role × permission matrix cell (including explicit deny cases: `viewer` cannot claim/write, `a2a-agent` cannot delete boards, foreign tenant denied).
  - Register `/v1/boards/*` and `/v1/tickets/*` route-to-permission mappings in `rust-api/src/policy/` and (for parity during transition) `a2a_server/policy_middleware.py`.
- **Files:**
  - Modify: `policies/data.json`, `policies/authz.rego`, `policies/*_test.rego`
  - Modify: `rust-api/src/policy/input.rs` (and route policy map), `a2a_server/policy_middleware.py`
  - Modify: `tests/test_policy.py`, `tests/test_policy_middleware.py`
- **Acceptance Criteria:**
  - All 7 permissions pass role allow/deny tests across all roles and SPIFFE/OIDC/API-key auth sources.
  - Default API key scopes remain `["tasks:read", "tasks:write"]` (board/ticket scopes are opt-in).
- **Verification:**
  ```bash
  make policy-test
  ```

---

#### `BRD-03`: Pure Rust Board Domain Model, State Machine & Guardrail Logic
- **Priority:** `P0` | **Type:** `task` | **Blocked By:** `None`
- **Target Agent / Capabilities:** `rust-backend`
- **Scope:**
  - Create `rust-api/src/boards/` (zero third-party dependencies, pure deterministic logic with no network/DB/clock I/O):
    - `mod.rs`, `types.rs`: `WorkflowCategory`, `TicketType`, `ClaimRole`, `ForgejoSyncMode`, `RelationType`, `BoardKey` / `TicketKey` validation (strict regex/control-char checks matching `mcp_send_to_agent.rs`).
    - `state_machine.rs`: Transition validation rules across the 8 canonical categories (`backlog`, `ready`, `in_progress`, `in_review`, `changes_requested`, `blocked`, `done`, `cancelled`), claimable category checks, and blocker-clearing predicates.
    - `rank.rs`: Fractional rank midpoint calculation and rebalance detector for drag-and-drop ordering.
    - `guardrails.rs`: Pure validators for `spawn_depth`, `max_children_per_ticket`, `acceptance_criteria` bounds (max 50 items), description bounds (64 KiB), and untrusted `external_context` prompt-fencing formatter.
    - `automation.rs`: Pure evaluator for `board_automation_rules` (matching trigger + conditions → ordered deterministic actions).
  - Export `pub mod boards;` in `rust-api/src/lib.rs`.
- **Files:**
  - Create: `rust-api/src/boards/{mod.rs,types.rs,state_machine.rs,rank.rs,guardrails.rs,automation.rs}`
  - Modify: `rust-api/src/lib.rs`
- **Acceptance Criteria:**
  - 100% pure unit-tested domain logic covering all valid/invalid transitions, rank collisions, spawn-depth overflow, control-char rejection, and automation rule evaluation.
  - Zero third-party crates added to `rust-api/Cargo.toml`.
- **Verification:**
  ```bash
  cargo test --manifest-path rust-api/Cargo.toml --locked --offline boards::
  ```

---

### Wave 1 — Core Control Plane

---

#### `BRD-04`: Boards, Columns & Automation Rules Repository + REST Endpoints
- **Priority:** `P1` | **Type:** `task` | **Blocked By:** `BRD-01`, `BRD-02`, `BRD-03`
- **Target Agent / Capabilities:** `rust-backend`, `postgres`
- **Scope:**
  - Implement PostgreSQL repository and HTTP handlers in `rust-api/src/postgres/boards_http.rs` (gated by `CODETETHER_BOARDS_ENABLED`):
    - `POST /v1/boards` (auto-seeds default 7 columns: `Backlog`, `Ready`, `In Progress`, `In Review`, `Changes Requested`, `Blocked`, `Done`, plus default Forgejo automation rules when `default_forgejo_repo` is set).
    - `GET /v1/boards`, `GET /v1/boards/{board_id}` (includes column ticket counts + WIP utilization), `PATCH /v1/boards/{board_id}`, `DELETE /v1/boards/{board_id}` (soft archive).
    - `PUT /v1/boards/{board_id}/columns` (atomic reorder/rename/WIP update; rejects configs missing a `ready` or `done` column or deleting a non-empty column).
  - Validate `workspace_id` ownership and `default_forgejo_repo` enrollment against operator config before persisting.
- **Files:**
  - Create: `rust-api/src/postgres/boards_repo.rs`, `rust-api/src/postgres/boards_http.rs`
  - Modify: `rust-api/src/postgres/mod.rs`, `rust-api/src/postgres/application_server.rs`
- **Acceptance Criteria:**
  - All board/column CRUD endpoints enforce OPA permissions (`boards:read/write/delete`), set `app.current_tenant_id`, and return `404` for cross-tenant IDs.
  - Creating a board returns seeded columns in deterministic position order.
- **Verification:**
  ```bash
  cargo test --manifest-path rust-api/Cargo.toml --locked --offline boards_http
  ```

---

#### `BRD-05`: Tickets, Dependencies (Cycle Detection), Comments & Audit Events REST API
- **Priority:** `P1` | **Type:** `task` | **Blocked By:** `BRD-01`, `BRD-02`, `BRD-03`
- **Target Agent / Capabilities:** `rust-backend`, `postgres`
- **Scope:**
  - Implement ticket CRUD, dependency DAG, comments, and `ticket_events` persistence + HTTP handlers:
    - `POST /v1/boards/{board_id}/tickets`: Atomically increments `boards.ticket_seq`, computes `ticket_key` (`<KEY>-<SEQ>`), honors `idempotency_key` (returning existing ticket on duplicate key), enforces `max_spawn_depth` / `max_children_per_ticket` and per-agent hourly rate limit, attaches optional `blocked_by` edges, and writes `ticket.created` event.
    - `GET /v1/boards/{board_id}/tickets`: Cursor-paginated filtered listing (`column_id`, `category`, `assignee_id`, `target_agent_name`, `capability`, `label`, `priority`, `claimable_only`, `forgejo_pr`, `q`).
    - `GET /v1/tickets/{ticket_id_or_key}`: Hydrates dependencies, `ticket_task_links`, `ticket_forgejo_links`, and recent comments.
    - `PATCH /v1/tickets/{ticket_id_or_key}`: Optimistic concurrency via `version` / `If-Match` (`409 Conflict` on mismatch).
    - `POST /v1/tickets/{ticket_id_or_key}/transition`: Validates column WIP limit, blocker constraints (cannot move to `in_progress` if open `blocks` exist unless admin override), and optional `claim_epoch` fencing.
    - `POST/DELETE /v1/tickets/{ticket_id_or_key}/dependencies`: Bounded recursive CTE (`MAX_DEPTH = 64`) cycle check rejecting cycles with `409 Conflict`; auto-blocks target if open blocker added.
    - `POST /v1/tickets/{ticket_id_or_key}/comments`: Appends `comment | handoff | review_summary | blocker` with actor provenance.
- **Files:**
  - Create: `rust-api/src/postgres/tickets_repo.rs`, `rust-api/src/postgres/tickets_http.rs`
  - Modify: `rust-api/src/postgres/mod.rs`, `rust-api/src/postgres/application_server.rs`
- **Acceptance Criteria:**
  - Duplicate `idempotency_key` returns identical ticket without incrementing `ticket_seq`.
  - Direct (`A → B → A`) and transitive (`A → B → C → A`) dependency cycles return `409 Conflict`.
  - Stale `version` on `PATCH` returns `409 Conflict`.
- **Verification:**
  ```bash
  cargo test --manifest-path rust-api/Cargo.toml --locked --offline tickets_
  ```

---

### Wave 2 — Atomic Claiming, Lifecycle Automation, SSE & Forgejo Links

---

#### `BRD-06`: Atomic Ticket Claiming, Heartbeat, Release, Handoff & Task Queue Bridge
- **Priority:** `P0` | **Type:** `task` | **Blocked By:** `BRD-04`, `BRD-05`
- **Target Agent / Capabilities:** `rust-backend`, `postgres`
- **Scope:**
  - Implement transactional claiming & handoff endpoints per TRD §4.3 & §5.1:
    - `POST /v1/tickets/{id_or_key}/claim` and `POST /v1/boards/{board_id}/tickets/claim-next` using `FOR UPDATE OF t SKIP LOCKED`, checking open `blocks` dependencies, destination column `wip_limit`, `claim_attempts < max_claim_attempts`, routing predicates (`target_agent_name`, `required_capabilities`, `model_ref`), and `finops_guard` budget check.
    - Inside the same transaction: increment `claim_epoch`, set `claim_lease_expires_at`, transition column to `in_progress` (or keep `in_review` when `claim_role = "review"`), insert linked `tasks` + `task_runs` rows with `metadata.board` envelope (TRD §5.3) and `ticket_task_links`, and emit `ticket.claimed`.
    - `POST /v1/tickets/{id_or_key}/heartbeat`: Validates matching `(claim_epoch, worker_id)` and extends both `tickets.claim_lease_expires_at` and `task_runs.lease_expires_at`.
    - `POST /v1/tickets/{id_or_key}/release`: Validates `claim_epoch`, releases claim to `ready` or `blocked`, records reason.
    - `POST /v1/tickets/{id_or_key}/handoff`: Validates `claim_epoch`, records structured `handoff` comment (`summary`, `pr_number`, `commit_sha`, `verification_notes`), updates routing hints (`target_agent_name`, `required_capabilities`), releases current lease, moves ticket to target column (`in_review`, `changes_requested`, or `ready`), and emits `ticket.handed_off`.
- **Files:**
  - Create: `rust-api/src/postgres/ticket_claim.rs`
  - Modify: `rust-api/src/postgres/tickets_http.rs`, `rust-api/src/postgres/mod.rs`
- **Acceptance Criteria:**
  - Two concurrent `claim` / `claim-next` callers never claim the same ticket; loser gets `409 Conflict` (explicit) or next eligible ticket / `204 No Content` (`claim-next`).
  - Stale `claim_epoch` on `heartbeat`, `release`, or `handoff` returns `409 Conflict` (`stale_claim_epoch`).
  - `preferred_session_id` is propagated to `metadata.resume_session_id` on `changes_requested` re-claims without forging Forgejo author verification metadata.
- **Verification:**
  ```bash
  cargo test --manifest-path rust-api/Cargo.toml --locked --offline ticket_claim
  ```

---

#### `BRD-07`: Lease Expiry Reaper, Task Completion Hook & Automatic Dependency Unblocker
- **Priority:** `P1` | **Type:** `task` | **Blocked By:** `BRD-05`, `BRD-06`
- **Target Agent / Capabilities:** `rust-backend`, `postgres`
- **Scope:**
  - Implement a background worker loop in `rust-api/src/postgres/board_reaper.rs` (started by `startup.rs` when `CODETETHER_BOARDS_ENABLED=true`):
    - **Lease Reaper (every 15s):** Scans expired leases (`claim_lease_expires_at < NOW()`), verifies `claim_epoch` under `FOR UPDATE SKIP LOCKED`, cancels/expires stale `task_runs` lease, and returns ticket to `ready` (or transitions to `blocked` with `blocked_reason = 'max_attempts_exceeded'` once `claim_attempts >= board.max_claim_attempts`).
    - **Dependency Unblocker:** Shared transactional helper invoked whenever any ticket enters `done` or `cancelled`. Finds all tickets where the completed ticket was a `blocks` source; for any dependent currently in `blocked` with zero remaining open blockers and no manual `blocked_reason`, transitions it to `ready` and emits `ticket.unblocked` + `ticket.ready`.
    - **Task-Terminal Sync Hook:** When a linked `tasks` row reaches terminal status (`completed | failed | cancelled`), updates `ticket_task_links.status`/`completed_at` and (for non-PR tasks or failed runs) transitions/releases ticket safely under `claim_epoch` verification.
- **Files:**
  - Create: `rust-api/src/postgres/board_reaper.rs`
  - Modify: `rust-api/src/postgres/mod.rs`, `rust-api/src/startup.rs`, `rust-api/src/postgres/tickets_repo.rs`
- **Acceptance Criteria:**
  - Expired leases are reclaimed within 60s and never clobber a newer `claim_epoch`.
  - Completing the last blocker automatically moves a `blocked` downstream ticket to `ready` atomically.
- **Verification:**
  ```bash
  cargo test --manifest-path rust-api/Cargo.toml --locked --offline board_reaper
  ```

---

#### `BRD-08`: Board Live SSE Stream (`Last-Event-ID` Replay) & Worker Wakeup Signals
- **Priority:** `P1` | **Type:** `task` | **Blocked By:** `BRD-04`, `BRD-05`
- **Target Agent / Capabilities:** `rust-backend`
- **Scope:**
  - Implement `rust-api/src/http/board_streams.rs` mirroring the atomic replay+subscribe pattern of `rust-api/src/http/worker_streams.rs`.
  - Expose `GET /v1/boards/{board_id}/events` (`boards:read`), supporting `Last-Event-ID` cursor replay from `ticket_events.seq`, tenant isolation, bounded per-board subscriber limits, and periodic keepalive comments.
  - Wire board mutations (`ticket.created`, `ticket.claimed`, `ticket.transitioned`, `ticket.unblocked`, `ticket.handed_off`, `ticket.forgejo_updated`) to broadcast sanitized non-sensitive summaries to `BoardStreams` and emit scoped `ticket.ready` hints onto `WorkerStreams` for eligible connected workers.
- **Files:**
  - Create: `rust-api/src/http/board_streams.rs`
  - Modify: `rust-api/src/http/mod.rs`, `rust-api/src/postgres/boards_http.rs`, `rust-api/src/postgres/tickets_http.rs`, `rust-api/src/startup.rs`
- **Acceptance Criteria:**
  - Reconnecting clients with `Last-Event-ID` receive missed `ticket_events` in exact `seq` order with zero gaps or cross-tenant leaks.
  - SSE payloads never include prompts, credentials, or raw transcripts.
- **Verification:**
  ```bash
  cargo test --manifest-path rust-api/Cargo.toml --locked --offline board_streams
  ```

---

#### `BRD-09`: Ticket–Forgejo Link Repository, Branch/Trailer Correlator & Link Endpoint
- **Priority:** `P1` | **Type:** `task` | **Blocked By:** `BRD-05`
- **Target Agent / Capabilities:** `forgejo-integration`, `rust-backend`
- **Scope:**
  - Implement pure correlation parser in `rust-api/src/forgejo/board_correlation.rs`:
    - Extract ticket key/ID from branch names (`codetether/ticket-<board>-<num>`), PR body/commit trailers (`Ticket: <KEY>`, `CodeTether-Ticket-ID: <uuid>`), and issue-closing references (`Closes #<N>` / `Fixes #<N>`).
    - Deterministic branch name generator (`codetether/ticket-<key_lower>`) and PR trailer formatter.
  - Implement PostgreSQL repository & endpoint `POST /v1/tickets/{id_or_key}/forgejo-links` (`tickets:write`) to attach/upsert `issue`, `pull_request`, `branch`, and `commit` links in `ticket_forgejo_links`.
  - Validate `repository` against operator-configured enrolled repositories (`CODETETHER_FORGEJO_PUBLICATION_FILE`) for tenant/workspace scope before writing.
- **Files:**
  - Create: `rust-api/src/forgejo/board_correlation.rs`, `rust-api/src/postgres/ticket_forgejo_links.rs`
  - Modify: `rust-api/src/forgejo/mod.rs`, `rust-api/src/postgres/tickets_http.rs`, `rust-api/src/postgres/mod.rs`
- **Acceptance Criteria:**
  - Unenrolled or cross-tenant repositories are rejected fail-closed (`403 Forbidden`).
  - Correlation parser handles mixed case, multiple trailers, and rejects control characters or spoofed repo names.
- **Verification:**
  ```bash
  cargo test --manifest-path rust-api/Cargo.toml --locked --offline board_correlation
  ```

---

### Wave 3 — MCP Agent Tools, Forgejo Webhook/Merge Automation & Dashboard Foundation

---

#### `BRD-10`: MCP Tool Suite for Autonomous Agents (13 Tools)
- **Priority:** `P0` | **Type:** `task` | **Blocked By:** `BRD-04`, `BRD-05`, `BRD-06`, `BRD-09`
- **Target Agent / Capabilities:** `rust-backend`, `mcp`
- **Scope:**
  - Create `rust-api/src/postgres/mcp_boards.rs` implementing all 13 MCP tools from TRD §5.2 with static JSON schemas (`additionalProperties: false`) and strict OPA checks:
    - `board_list`, `board_get`
    - `ticket_create`, `ticket_list`, `ticket_get`, `ticket_update`, `ticket_transition`, `ticket_comment`
    - `ticket_claim`, `ticket_heartbeat`, `ticket_handoff`, `ticket_release`, `ticket_link_forgejo`
  - Register tool definitions and dispatch arms in `rust-api/src/postgres/mcp_ralph.rs` (when `CODETETHER_BOARDS_ENABLED=true`).
  - Reject forged fields (`tenant_id`, `created_by_id`, arbitrary `metadata`) just like `mcp_send_to_agent.rs`.
- **Files:**
  - Create: `rust-api/src/postgres/mcp_boards.rs`
  - Modify: `rust-api/src/postgres/mcp_ralph.rs`, `rust-api/src/postgres/mod.rs`
- **Acceptance Criteria:**
  - Every tool validates input schema strictly (`additionalProperties: false`), enforces its exact OPA permission, and returns structured JSON via `mcp_registry::output`.
  - Unit tests cover schema validation, forged-field rejection, and agent-to-agent `ticket_create` → `ticket_claim` → `ticket_handoff` flow.
- **Verification:**
  ```bash
  cargo test --manifest-path rust-api/Cargo.toml --locked --offline mcp_boards
  ```

---

#### `BRD-11`: Inbound Forgejo Webhook Projection & Board Automation Rule Engine
- **Priority:** `P0` | **Type:** `task` | **Blocked By:** `BRD-06`, `BRD-07`, `BRD-09`
- **Target Agent / Capabilities:** `forgejo-integration`, `rust-backend`
- **Scope:**
  - Hook into existing signed Forgejo webhook intake (`POST /v1/webhooks/forgejo`, verified by `rust-api/src/forgejo/webhook.rs`) to project verified events onto linked tickets per TRD §6.1:
    - `issues.opened` / `labeled` (only for boards with `forgejo_issue_sync_mode = 'bidirectional'`, storing body in untrusted `external_context`).
    - `pull_request` (`opened`, `reopened`, `synchronized`, `ready_for_review`, `converted_to_draft`, `closed` merged/unmerged).
    - `status` / commit checks updating `ci_state` & `ci_checks`.
    - `pull_request_review.submitted` updating `review_verdict` (`APPROVED` / `CHANGES_REQUESTED`), mirroring review summary comment, and transitioning ticket to `changes_requested` with author `preferred_session_id`.
    - `issue_comment.created` parsing authorized slash commands (`/ct claim`, `/ct retry`, `/ct block`, `/ct priority P1`) and mirroring non-echo comments.
  - Execute matching `board_automation_rules` using `boards::automation` (including invoking `BRD-07` dependency unblocker on `pr_merged`).
  - Deduplicate every projection using exact-body SHA-256 digest + `ticket_events.dedupe_key`.
- **Files:**
  - Create: `rust-api/src/forgejo/board_projection.rs`, `rust-api/src/postgres/forgejo_board_sync.rs`
  - Modify: `rust-api/src/forgejo/mod.rs`, `rust-api/src/postgres/mod.rs` (webhook handler wiring)
- **Acceptance Criteria:**
  - Replaying the same webhook delivery is 100% idempotent (zero duplicate comments, links, or transitions).
  - Routing/tenant is resolved exclusively from operator enrollment config, never from webhook JSON.
  - PR merge transitions ticket to `done` and unblocks downstream `blocked` tickets.
- **Verification:**
  ```bash
  cargo test --manifest-path rust-api/Cargo.toml --locked --offline board_projection
  ```

---

#### `BRD-12`: Outbound Forgejo Sync, `merge_gate` Auto-Merge, Echo Suppression & Periodic Reconciler
- **Priority:** `P1` | **Type:** `task` | **Blocked By:** `BRD-09`, `BRD-11`
- **Target Agent / Capabilities:** `forgejo-integration`, `rust-backend`
- **Scope:**
  - Implement outbound Forgejo helpers in `rust-api/src/forgejo/board_outbound.rs`:
    - Duplicate-PR prevention: check `ticket_forgejo_links` + `forgejo::Client::find_open_pull_request(branch)` before creating a PR.
    - Comment/issue mirroring with `<!-- codetether-event:<uuid> -->` marker and `forgejo_comment_id` persistence so inbound webhooks suppress echoes.
    - Auto-merge trigger: when `board.auto_merge_on_gate_pass = true` and `ci_passed` or `review_approved` fires, fetch fresh Forgejo PR/checks/reviews snapshot, run `forgejo::merge_gate::evaluate()` + native owner approval check, and execute merge via existing `merge_transport.rs`.
  - Add periodic reconciliation worker (every 5 minutes) for active `in_progress`/`in_review`/`changes_requested` tickets with Forgejo links to heal missed webhooks.
- **Files:**
  - Create: `rust-api/src/forgejo/board_outbound.rs`, `rust-api/src/postgres/board_reconciler.rs`
  - Modify: `rust-api/src/forgejo/mod.rs`, `rust-api/src/startup.rs`, `rust-api/src/postgres/mod.rs`
- **Acceptance Criteria:**
  - Outbound comment mirror followed by Forgejo webhook echo creates 0 duplicate `ticket_comments`.
  - Auto-merge refuses any PR failing `merge_gate::evaluate()` (draft, missing required check, branch mismatch, missing native owner approval).
  - Reconciler converges stale PR state when webhook delivery is simulated as dropped.
- **Verification:**
  ```bash
  cargo test --manifest-path rust-api/Cargo.toml --locked --offline board_outbound
  ```

---

#### `BRD-13`: Next.js Dashboard API Client, SSE Hook, Navigation & Board Switcher
- **Priority:** `P1` | **Type:** `task` | **Blocked By:** `BRD-04`, `BRD-05`, `BRD-08`
- **Target Agent / Capabilities:** `frontend-web`
- **Scope:**
  - Add typed TypeScript API client (`web/src/lib/boards-api.ts`) covering all `/v1/boards/*` and `/v1/tickets/*` endpoints + TypeScript domain models.
  - Add `useBoardStream(boardId)` hook using `EventSource` with `Last-Event-ID` reconnect and optimistic state reconciliation.
  - Add `/dashboard/boards` ("Boards") to `DashboardNavigation.tsx` (`primaryRoutes`) and `web/src/app/(dashboard)/layout.tsx`.
  - Build `/dashboard/boards/page.tsx` (board index, create-board modal with Forgejo repo & sync mode selector) and `/dashboard/boards/[boardKey]/page.tsx` shell (filter bar, view switcher tabs: Kanban / Table / Graph / Settings, and Board Settings panel for columns, WIP limits, and automation rules).
- **Files:**
  - Create: `web/src/lib/boards-api.ts`, `web/src/hooks/useBoardStream.ts`
  - Create: `web/src/app/(dashboard)/dashboard/boards/page.tsx`, `web/src/app/(dashboard)/dashboard/boards/[boardKey]/page.tsx`, `web/src/app/(dashboard)/dashboard/boards/[boardKey]/BoardSettingsPanel.tsx`
  - Modify: `web/src/components/DashboardNavigation.tsx`, `web/src/app/(dashboard)/layout.tsx`
- **Acceptance Criteria:**
  - Authenticated users can list, create, configure, and open boards; unauthorized/viewer users see read-only controls.
  - SSE stream reconnects cleanly and patches client state without full-page reloads.
- **Verification:**
  ```bash
  cd web && npm run typecheck && npm run lint
  ```

---

### Wave 4 — Agent Worker Runtime & Full Interactive Dashboard Views

---

#### `BRD-14`: `codetether-agent` Worker Board-Claim Pull Loop & Coupled Heartbeats
- **Priority:** `P1` | **Type:** `task` | **Blocked By:** `BRD-06`, `BRD-10`
- **Target Agent / Capabilities:** `rust-agent-worker`, `persistent-workspace`
- **Scope:**
  - Inside `codetether-agent/` submodule (`crates/codetether-a2a-worker-core/`):
    - Parse `metadata.board` (`board_id`, `ticket_id`, `ticket_key`, `claim_epoch`, `claim_role`, `forgejo_repository`, `forgejo_branch`, `forgejo_pr_number`) in `task_config/task_context.rs`.
    - Add optional opt-in `--board-claim` / `CODETETHER_WORKER_BOARD_CLAIM` pull mode in `claim/` that calls `POST /v1/boards/{id}/tickets/claim-next` when idle (or upon `ticket.ready` SSE wakeup).
    - Couple ticket lease renewal (`POST /v1/tickets/{id}/heartbeat` with `claim_epoch`) into `heartbeat.rs` alongside `task_runs` heartbeat; abort execution cleanly if API returns `409 stale_claim_epoch`.
    - In `preparation/`, check out or create `forgejo_branch` (`codetether/ticket-<key>`) and inject `Ticket: <KEY>` / `CodeTether-Ticket-ID: <uuid>` commit/PR trailer context.
- **Files:**
  - Modify (inside `codetether-agent/`):
    - `crates/codetether-a2a-worker-core/src/task_config/task_context.rs`
    - `crates/codetether-a2a-worker-core/src/claim/`
    - `crates/codetether-a2a-worker-core/src/heartbeat.rs`
    - `crates/codetether-a2a-worker-core/src/preparation/`
- **Acceptance Criteria:**
  - Worker claims a ready ticket, checks out `codetether/ticket-<key>`, keeps ticket lease alive during long runs, and aborts cleanly on `409 stale_claim_epoch`.
  - Existing non-board task execution behavior is completely unchanged.
- **Verification:**
  ```bash
  cd codetether-agent && cargo test -p codetether-a2a-worker-core
  ```

---

#### `BRD-15`: Interactive Kanban Board View (Drag-and-Drop, Swimlanes & Live Forgejo PR Pills)
- **Priority:** `P1` | **Type:** `task` | **Blocked By:** `BRD-13`
- **Target Agent / Capabilities:** `frontend-web`
- **Scope:**
  - Build the Kanban board UI under `web/src/app/(dashboard)/dashboard/boards/[boardKey]/components/`:
    - `KanbanBoard.tsx`: Horizontal column layout with WIP-limit counters (amber at limit, red on override), optional swimlane grouping (None, Assignee/Agent, Priority, Parent Epic, Forgejo Repo), and quick-create card inline input.
    - `TicketCard.tsx`: Displays ticket key, type icon, priority pill, labels, active agent claim badge (pulsing dot + agent name + remaining lease countdown), blocker count badge, and **Forgejo PR pill** (`#108` + CI dot + review verdict icon + direct external link).
    - Drag-and-drop column transitions & fractional-rank reordering with optimistic UI and clean error toast + rollback when API returns `409 Conflict` (WIP limit, unresolved blocker, or version mismatch).
    - Live SSE updates animate/move cards automatically as agents claim, hand off, or land PRs.
- **Files:**
  - Create: `web/src/app/(dashboard)/dashboard/boards/[boardKey]/components/{KanbanBoard.tsx,KanbanColumn.tsx,TicketCard.tsx,ForgejoPrBadge.tsx,QuickCreateModal.tsx}`
  - Modify: `web/src/app/(dashboard)/dashboard/boards/[boardKey]/page.tsx`
- **Acceptance Criteria:**
  - Dragging a blocked card to `In Progress` rolls back and surfaces the exact blocker ticket keys.
  - Card updates emitted via SSE appear within 500ms without page refresh.
- **Verification:**
  ```bash
  cd web && npm run typecheck && npm run build
  ```

---

#### `BRD-16`: Ticket Detail Drawer, Table/Backlog View & Dependency Graph View
- **Priority:** `P1` | **Type:** `task` | **Blocked By:** `BRD-13`, `BRD-09`
- **Target Agent / Capabilities:** `frontend-web`
- **Scope:**
  - Build remaining board views and full ticket inspector:
    - `TicketDetailDrawer.tsx` & `/dashboard/boards/[boardKey]/[ticketKey]/page.tsx`: Editable title/markdown description, interactive acceptance criteria checklist, routing panel (`target_agent_name`, `required_capabilities`, `model_ref`, `workspace_id`), **Forgejo Panel** (linked issue, copyable branch, PR card with individual CI checks, review verdicts, merge-gate readiness, and manual "Approve & Merge" action), **Execution Runs Panel** (linked `tasks`/`task_runs` with links to `/dashboard/sessions`), Dependencies/Sub-tickets manager, and interleaved Comments + Handoff + Event timeline.
    - `TableBacklogView.tsx`: Sortable/filterable spreadsheet view with bulk priority/column/routing actions.
    - `DependencyGraphView.tsx`: Interactive DAG visualization showing `blocks` edges, highlighted critical path / blocked chains, and click-to-inspect ticket drawer.
- **Files:**
  - Create: `web/src/app/(dashboard)/dashboard/boards/[boardKey]/components/{TicketDetailDrawer.tsx,ForgejoPanel.tsx,ExecutionRunsPanel.tsx,TableBacklogView.tsx,DependencyGraphView.tsx}`
  - Create: `web/src/app/(dashboard)/dashboard/boards/[boardKey]/[ticketKey]/page.tsx`
- **Acceptance Criteria:**
  - All ticket fields, dependencies, Forgejo PR checks, and execution runs render accurately and update live via SSE.
  - Deep link from any execution run navigates directly to the corresponding `/dashboard/sessions` transcript.
- **Verification:**
  ```bash
  cd web && npm run typecheck && npm run build
  ```

---

### Wave 5 — Observability, Concurrency Verification & Canary Rollout

---

#### `BRD-17`: Observability Metrics, Postgres Wire Concurrency Stress & Forgejo Fixture E2E Suite
- **Priority:** `P0` | **Type:** `task` | **Blocked By:** `BRD-06`, `BRD-07`, `BRD-10`, `BRD-11`, `BRD-12`
- **Target Agent / Capabilities:** `qa-e2e`, `rust-backend`, `postgres`
- **Scope:**
  - Expose Prometheus metrics from TRD §9.2 (`codetether_board_tickets_total`, `codetether_board_claim_attempts_total`, `codetether_board_lease_expirations_total`, `codetether_board_forgejo_sync_total`, `codetether_board_ticket_cycle_time_seconds`).
  - Add disposable-PostgreSQL wire integration tests (`rust-api/tests/boards_postgres_wire.rs`):
    - Cross-tenant negative RLS tests across all 9 tables.
    - 50 concurrent workers hammering `claim-next` on 10 tickets → assert exactly 10 claims, `0` double-claims, strict priority/rank order, WIP-limit adherence, and `blocked_by` exclusion.
    - Stale `claim_epoch` fencing & lease expiration reclamation.
    - Full Forgejo fixture E2E loop: Planner Agent (`ticket_create`) → Coding Agent (`ticket_claim`) → PR opened webhook (`in_review`) → `CHANGES_REQUESTED` webhook (`changes_requested`) → re-claim & fix → `APPROVED` + green CI → `merge_gate` merge → `done` → dependent ticket auto-unblocks to `ready`.
- **Files:**
  - Modify: `rust-api/src/postgres/` (metrics registration)
  - Create: `rust-api/tests/boards_postgres_wire.rs`, `rust-api/tests/boards_forgejo_e2e.rs`
- **Acceptance Criteria:**
  - Zero double-claims across 50-worker contention test; 100% pass on cross-tenant RLS isolation and Forgejo full-loop fixture test.
- **Verification:**
  ```bash
  cargo test --manifest-path rust-api/Cargo.toml --locked --offline \
    --test boards_postgres_wire --test boards_forgejo_e2e -- --ignored --nocapture
  ```

---

#### `BRD-18`: Dashboard E2E Tests, Helm Feature Flag & Canary Operations Runbook
- **Priority:** `P1` | **Type:** `task` | **Blocked By:** `BRD-14`, `BRD-15`, `BRD-16`, `BRD-17`
- **Target Agent / Capabilities:** `qa-e2e`, `frontend-web`
- **Scope:**
  - Add Cypress/Playwright E2E tests in `cypress/e2e/agent-boards.cy.js` covering: board creation, ticket creation, drag-and-drop transition, blocked-card rejection toast, live SSE update when an agent claims a ticket via API, and Forgejo PR pill rendering.
  - Wire `CODETETHER_BOARDS_ENABLED` into Helm chart (`chart/a2a-server/values.yaml`, `templates/deployment.yaml`) defaulting to `false`.
  - Add operational runbook `docs/operations/agent-work-board.md` (canary enablement order, RLS diagnostics check, metrics checklist, instant rollback via `CODETETHER_BOARDS_ENABLED=false`) and link ADR/TRD in `docs/README.md`.
- **Files:**
  - Create: `cypress/e2e/agent-boards.cy.js`, `docs/operations/agent-work-board.md`
  - Modify: `chart/a2a-server/values.yaml`, `chart/a2a-server/templates/deployment.yaml`, `docs/README.md`
- **Acceptance Criteria:**
  - Helm template renders cleanly with both `boards.enabled=false` and `boards.enabled=true`.
  - E2E suite passes against local stack; rollback runbook verified non-destructive.
- **Verification:**
  ```bash
  helm template chart/a2a-server --set boards.enabled=true > /dev/null
  ```

---

## 4. Machine-Readable Task Manifest (Ready for Agent Dispatch)

```json
[
  {"key":"BRD-01","wave":0,"priority":0,"capabilities":["rust-backend","postgres"],"blocked_by":[],"title":"PostgreSQL schema & forced RLS migrations (174, 175)"},
  {"key":"BRD-02","wave":0,"priority":0,"capabilities":["policy-security","rust-backend"],"blocked_by":[],"title":"OPA RBAC permissions & policy middleware route rules"},
  {"key":"BRD-03","wave":0,"priority":0,"capabilities":["rust-backend"],"blocked_by":[],"title":"Pure Rust board domain model, state machine & guardrails"},
  {"key":"BRD-04","wave":1,"priority":1,"capabilities":["rust-backend","postgres"],"blocked_by":["BRD-01","BRD-02","BRD-03"],"title":"Boards, columns & automation rules repository + REST API"},
  {"key":"BRD-05","wave":1,"priority":1,"capabilities":["rust-backend","postgres"],"blocked_by":["BRD-01","BRD-02","BRD-03"],"title":"Tickets, dependency cycle detection, comments & events REST API"},
  {"key":"BRD-06","wave":2,"priority":0,"capabilities":["rust-backend","postgres"],"blocked_by":["BRD-04","BRD-05"],"title":"Atomic ticket claim, heartbeat, release, handoff & task queue bridge"},
  {"key":"BRD-07","wave":2,"priority":1,"capabilities":["rust-backend","postgres"],"blocked_by":["BRD-05","BRD-06"],"title":"Lease expiry reaper, task completion hook & dependency unblocker"},
  {"key":"BRD-08","wave":2,"priority":1,"capabilities":["rust-backend"],"blocked_by":["BRD-04","BRD-05"],"title":"Board live SSE stream (Last-Event-ID replay) & worker wakeups"},
  {"key":"BRD-09","wave":2,"priority":1,"capabilities":["forgejo-integration","rust-backend"],"blocked_by":["BRD-05"],"title":"Ticket-Forgejo link repo, branch/trailer correlator & link API"},
  {"key":"BRD-10","wave":3,"priority":0,"capabilities":["rust-backend","mcp"],"blocked_by":["BRD-04","BRD-05","BRD-06","BRD-09"],"title":"MCP tool suite for autonomous agents (13 board/ticket tools)"},
  {"key":"BRD-11","wave":3,"priority":0,"capabilities":["forgejo-integration","rust-backend"],"blocked_by":["BRD-06","BRD-07","BRD-09"],"title":"Inbound Forgejo webhook projection & automation rule executor"},
  {"key":"BRD-12","wave":3,"priority":1,"capabilities":["forgejo-integration","rust-backend"],"blocked_by":["BRD-09","BRD-11"],"title":"Outbound Forgejo sync, merge_gate auto-merge, echo suppression & reconciler"},
  {"key":"BRD-13","wave":3,"priority":1,"capabilities":["frontend-web"],"blocked_by":["BRD-04","BRD-05","BRD-08"],"title":"Next.js dashboard API client, SSE hook, nav & board switcher"},
  {"key":"BRD-14","wave":4,"priority":1,"capabilities":["rust-agent-worker","persistent-workspace"],"blocked_by":["BRD-06","BRD-10"],"title":"codetether-agent worker board-claim pull loop & coupled heartbeats"},
  {"key":"BRD-15","wave":4,"priority":1,"capabilities":["frontend-web"],"blocked_by":["BRD-13"],"title":"Interactive Kanban board UI (DnD, swimlanes & Forgejo PR pills)"},
  {"key":"BRD-16","wave":4,"priority":1,"capabilities":["frontend-web"],"blocked_by":["BRD-13","BRD-09"],"title":"Ticket detail drawer, table/backlog view & dependency graph UI"},
  {"key":"BRD-17","wave":5,"priority":0,"capabilities":["qa-e2e","rust-backend","postgres"],"blocked_by":["BRD-06","BRD-07","BRD-10","BRD-11","BRD-12"],"title":"Prometheus metrics, 50-worker claim concurrency, RLS & Forgejo fixture E2E"},
  {"key":"BRD-18","wave":5,"priority":1,"capabilities":["qa-e2e","frontend-web"],"blocked_by":["BRD-14","BRD-15","BRD-16","BRD-17"],"title":"Dashboard Cypress E2E, Helm feature flag & canary runbook"}
]
```
