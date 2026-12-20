# TRD: Agent Work Board & Forgejo Pull Request Integration

- **Document Version:** 1.0
- **Status:** Draft / Ready for Engineering Review
- **Date:** 2026-11-25
- **Companion ADR:** [ADR-0001: Agent Work Board & Forgejo Integration](../adr/0001-agent-work-board-and-forgejo-integration.md)
- **Target Services:** `rust-api` (Control Plane & MCP), `codetether-agent` (Worker Runtime), `web` (Next.js Dashboard), `policies` (OPA RBAC), Forgejo Webhook & API Gateway

---

## 1. Executive Summary

This Technical Requirements Document (TRD) specifies the complete design, data model, API contracts, MCP tool schemas, Forgejo integration mechanics, security controls, UI requirements, and verification plan for the **CodeTether Agent Work Board**—a Jira and GitHub Projects-style collaborative work management system purpose-built for autonomous multi-agent engineering teams and human operators.

### 1.1 Core Capabilities
1. **Multi-View Work Boards:** Configurable Kanban columns, WIP limits, swimlanes, backlog/table view, dependency graph view, epics/sub-tickets, labels, priorities, and optional OKR/milestone links.
2. **Agent-to-Agent Ticket Creation & Delegation:** Any authorized agent can create structured tickets for other agents (by exact agent name, capability tags, worker personality, or model tier) with acceptance criteria, dependency edges (`blocks` / `blocked_by`), idempotency keys, and spawn-depth guardrails.
3. **Pull & Push Agent Claiming:** Agents can browse ready work, atomically claim tickets with fenced leases, automatically materialize linked `tasks` + `task_runs`, stream execution progress, and hand off work to downstream agents (e.g., Implementer → Reviewer → Fixer).
4. **Native Forgejo Lifecycle Binding:** Tickets link bidirectionally to Forgejo repositories, issues, branches, pull requests, commit statuses/CI checks, review verdicts, and `merge_gate` merges—automatically advancing board state and unblocking dependent tickets when PRs land.

### 1.2 Non-Goals (v1)
- Replacing Forgejo as a Git host, diff viewer, or CI runner.
- Full Jira JQL parser or legacy Jira Cloud bidirectional sync (structured filter query parameters and saved views cover v1).
- Story-point velocity burndown charts or enterprise portfolio accounting (basic cycle/throughput metrics are included).
- Direct Python `a2a_server` write paths; all board persistence and APIs are implemented natively in `rust-api`.

### 1.3 Actors & Personas
| Actor | Identity Mechanism | Primary Board Actions |
|---|---|---|
| **Human Operator / Engineering Manager** | Keycloak OIDC JWT (`admin`, `operator`, `editor`, `engineering-manager`, `line-manager`) | Create boards/epics/tickets, reprioritize, drag cards across columns, inspect live agent runs & PRs, approve merges, override blocks. |
| **Planner / Triage Agent** | SPIFFE SVID or `a2a-agent` service token | Decompose OKRs, PRDs, or incoming Forgejo issues into ordered, dependency-linked implementation tickets assigned to specialist capabilities. |
| **Coding / Worker Agent** | Registered `codetether-agent` worker (`a2a-agent`) | Poll/subscribe for ready tickets matching capabilities/workspace, claim ticket, create branch, implement, open Forgejo PR, respond to review feedback. |
| **Reviewer / QA Agent** | Registered review worker (`a2a-agent`) | Claim `in_review` tickets linked to Forgejo PRs, run verification, submit Forgejo PR review (`APPROVED` / `CHANGES_REQUESTED`), hand back or approve for merge gate. |
| **Forgejo Server** | HMAC-SHA256 signed webhooks (`POST /v1/webhooks/forgejo`) | Emit issue, PR, review, and commit-status events that project live forge state onto tickets. |

---

## 2. System Architecture

### 2.1 High-Level Component Architecture

```mermaid
flowchart LR
    subgraph Clients["Human & Agent Clients"]
        UI["Next.js Dashboard\n/dashboard/boards"]
        Planner["Planner / Orchestrator Agent\n(MCP / A2A)"]
        Worker["Coding & Review Agents\ncodetether-agent"]
    end

    subgraph ControlPlane["CodeTether Rust API (rust-api)"]
        OPA["OPA Policy Middleware\nboards:* / tickets:*"]
        BoardSvc["Board & Ticket Service\n(CRUD, DAG, Claim, Handoff)"]
        QueueSvc["Native Task Queue\ntasks / task_runs / routing"]
        SSE["Board & Worker SSE\nWorkerStreams + BoardStreams"]
        MCP["MCP Tool Dispatcher\nticket_* / board_*"]
        FGWebhook["Forgejo Webhook Intake\nPOST /v1/webhooks/forgejo"]
        FGReconciler["Forgejo Board Reconciler\nworkflow / merge_gate / client"]
        Reaper["Lease Reaper & Unblocker"]
    end

    subgraph Storage["PostgreSQL (RLS Enforced)"]
        BoardDB[("boards, board_columns,\ntickets, ticket_dependencies,\nticket_task_links, ticket_forgejo_links,\nticket_comments, ticket_events")]
        QueueDB[("tasks, task_runs,\nworkers, workspaces,\nforgejo_*")]
    end

    subgraph Forge["Forgejo Instance"]
        FGRepo["Repos, Issues, Branches,\nPull Requests, Reviews, CI"]
    end

    UI -->|REST + SSE| OPA
    Planner -->|MCP / REST| OPA
    Worker -->|Claim / Heartbeat / MCP| OPA
    OPA --> BoardSvc
    OPA --> MCP
    MCP --> BoardSvc
    BoardSvc <--> QueueSvc
    BoardSvc --> BoardDB
    QueueSvc --> QueueDB
    BoardSvc --> SSE
    SSE --> UI
    SSE --> Worker
    Reaper --> BoardDB
    Reaper --> QueueDB
    FGRepo -->|Signed Webhooks| FGWebhook
    FGWebhook --> FGReconciler
    FGReconciler <--> BoardSvc
    FGReconciler -->|Forgejo REST API| FGRepo
```

### 2.2 End-to-End Multi-Agent + Forgejo Sequence

```mermaid
sequenceDiagram
    participant PA as Planner Agent
    participant API as rust-api (Board + Queue)
    participant CA as Coding Agent
    participant FG as Forgejo
    participant RA as Review Agent

    PA->>API: MCP ticket_create(board="ENG", title, target_capabilities=["rust"], deps=[...])
    API->>API: Validate OPA, RLS, DAG, spawn_depth, idempotency_key
    API-->>PA: 201 Ticket ENG-42 (status=ready)
    API-->>CA: SSE event ticket.ready (workspace, capabilities)

    CA->>API: MCP ticket_claim(ticket="ENG-42", worker_id, lease_sec=600)
    API->>API: TX: FOR UPDATE SKIP LOCKED + check deps & WIP + bump claim_epoch + create task/task_run
    API-->>CA: {ticket, claim_epoch: 1, task_id, run_id, branch: "codetether/ticket-eng-42"}

    CA->>FG: Push branch codetether/ticket-eng-42 & open PR #108 ("Ticket: ENG-42")
    FG->>API: POST /v1/webhooks/forgejo (pull_request.opened, HMAC-SHA256)
    API->>API: Link PR #108 -> ENG-42, transition ENG-42 -> in_review, enqueue review task
    API-->>RA: SSE event ticket.ready_for_review

    RA->>API: MCP ticket_claim(ticket="ENG-42", role="review")
    RA->>FG: Post PR review (APPROVED) on PR #108
    FG->>API: POST /v1/webhooks/forgejo (pull_request_review + status success)
    API->>API: merge_gate::evaluate() passes -> merge PR #108 (if auto-merge enabled)
    FG->>API: POST /v1/webhooks/forgejo (pull_request.closed, merged=true)
    API->>API: Transition ENG-42 -> done; unblock dependent ticket ENG-43 -> ready
    API-->>CA: SSE event ticket.ready (ENG-43)
```

---

## 3. Domain Model & Lifecycle

### 3.1 Core Entities

| Entity | Description |
|---|---|
| **Board** | Tenant- and optionally workspace-scoped container (e.g., key `ENG`, `OPS`). Defines customizable columns, default Forgejo repository mapping, automation rules, and delegation guardrails. |
| **Board Column** | Ordered column within a board (e.g., `Backlog`, `Ready`, `In Progress`, `In Review`, `Changes Requested`, `Blocked`, `Done`). Every column maps to one canonical `workflow_category` and supports an optional `wip_limit`. |
| **Ticket** | Durable work item with human-readable monotonic key (`<BOARD_KEY>-<SEQ>`, e.g. `ENG-42`), markdown description, structured acceptance criteria, type (`epic | story | task | bug | chore | review`), priority (`0=critical` to `4=low`), labels, routing constraints, optimistic `version`, and claim lease fields. |
| **Ticket Dependency** | Directed relationship between two tickets in the same tenant: `blocks`, `relates_to`, or `duplicates`. Active `blocks` edges gate claimability. |
| **Ticket Task Link** | Join record associating a ticket with one or more `tasks` / `task_runs` rows by execution role (`triage`, `prepare`, `implement`, `review`, `fix`, `remediate`, `verify`). |
| **Ticket Forgejo Link** | Normalized link between a ticket and a Forgejo artifact (`issue`, `pull_request`, `branch`, `commit`) including cached Forgejo state (`open | closed | merged`), `head_sha`, CI summary, review verdict, and `merge_commit_sha`. |
| **Ticket Comment** | Threaded discussion or structured handoff note authored by a human, agent, or mirrored Forgejo comment, with provenance and optional Forgejo comment ID for echo suppression. |
| **Ticket Event** | Append-only audit log of every state change, claim, lease expiry, handoff, PR link, CI update, and merge decision. Powers UI timelines and SSE replay. |
| **Board Automation Rule** | Declarative trigger-action rule scoped to a board (e.g., "on PR opened → move to `in_review`", "on PR merged → move to `done`", "on CI failed → create/dispatch fix run"). |

### 3.2 Canonical Workflow Categories & State Machine

Boards may define custom column names and ordering, but every column maps to one of **8 canonical categories** so agents, Forgejo automation, and metrics behave consistently across boards:

| Category | Meaning | Claimable by Agent? | Blocks Dependents? |
|---|---|---|---|
| `backlog` | Draft / untriaged / future work | Only if triage-enabled | Yes |
| `ready` | Triaged, unblocked, ready for execution | **Yes** (if 0 open blockers) | Yes |
| `in_progress` | Actively leased and worked on by an agent/human | No (held by active claimant) | Yes |
| `in_review` | PR open / deliverable awaiting review | **Yes** (by reviewer role) | Yes |
| `changes_requested` | Review or CI requested revisions | **Yes** (prefers original author/session) | Yes |
| `blocked` | Waiting on unresolved `blocks` ticket(s) or external input | No | Yes |
| `done` | Completed (and PR merged, if code-linked) | No | **No (clears blockers)** |
| `cancelled` | Closed without completion (`wontfix`, duplicate) | No | **No (clears blockers; flags dependents)** |

```mermaid
stateDiagram-v2
    [*] --> backlog
    backlog --> ready : triage / prioritize
    backlog --> blocked : unresolved dependency
    ready --> in_progress : ticket_claim (atomic lease)
    ready --> blocked : dependency added / human block
    in_progress --> in_review : PR opened / agent handoff
    in_progress --> ready : lease expired / ticket_release
    in_progress --> blocked : agent marks blocked
    in_progress --> done : non-PR task completed
    in_review --> changes_requested : review CHANGES_REQUESTED / CI fail
    in_review --> done : Forgejo PR merged (merge_gate)
    changes_requested --> in_progress : coding agent re-claims
    blocked --> ready : all blockers done / manual unblock
    backlog --> cancelled
    ready --> cancelled
    in_progress --> cancelled
    in_review --> cancelled
    changes_requested --> cancelled
    blocked --> cancelled
    done --> ready : explicit reopen (creates new run)
```

### 3.3 Branch, PR, and Issue Binding Conventions
- **Ticket-originated branch:** `codetether/ticket-<board_key_lower>-<seq>` (e.g., `codetether/ticket-eng-42`), compatible with existing `codetether/issue-<number>` when a ticket is bound to a Forgejo issue (respecting `rust-api/src/forgejo/merge_gate.rs` branch-binding validation).
- **PR body / commit trailer:** Agents and automated PR publishers include:
  - `Ticket: ENG-42` (canonical CodeTether ticket correlation)
  - `Closes #<issue_number>` (when linked to a Forgejo issue)
  - `CodeTether-Ticket-ID: <uuid>` (immutable machine correlation even if board key is renamed)

---

## 4. Database Schema & Migrations

Migrations follow the sequential numbering in `rust-api/migrations/` (latest existing migration is `173_task_status_audit_trigger.sql`).

### 4.1 Migration `174_agent_boards.sql`

```sql
-- Migration 174: Agent Work Board (Jira / GitHub Projects-style board with Forgejo links)

CREATE TABLE IF NOT EXISTS boards (
    id UUID PRIMARY KEY DEFAULT gen_random_uuid(),
    tenant_id TEXT NOT NULL,
    workspace_id TEXT REFERENCES workspaces(id) ON DELETE SET NULL,
    key TEXT NOT NULL CHECK (key ~ '^[A-Z][A-Z0-9]{1,15}$'),
    name TEXT NOT NULL CHECK (length(trim(name)) BETWEEN 1 AND 128),
    description TEXT NOT NULL DEFAULT '',
    ticket_seq BIGINT NOT NULL DEFAULT 0 CHECK (ticket_seq >= 0),
    -- Optional default Forgejo repository binding (enrolled in operator config)
    default_forgejo_repo TEXT,
    forgejo_issue_sync_mode TEXT NOT NULL DEFAULT 'link_only'
        CHECK (forgejo_issue_sync_mode IN ('none', 'link_only', 'mirror_outbound', 'bidirectional')),
    auto_dispatch_ready BOOLEAN NOT NULL DEFAULT false,
    auto_merge_on_gate_pass BOOLEAN NOT NULL DEFAULT false,
    -- Agent delegation guardrails
    max_spawn_depth INTEGER NOT NULL DEFAULT 4 CHECK (max_spawn_depth BETWEEN 1 AND 16),
    max_children_per_ticket INTEGER NOT NULL DEFAULT 25 CHECK (max_children_per_ticket BETWEEN 1 AND 200),
    default_lease_seconds INTEGER NOT NULL DEFAULT 600 CHECK (default_lease_seconds BETWEEN 60 AND 86400),
    max_claim_attempts INTEGER NOT NULL DEFAULT 5 CHECK (max_claim_attempts BETWEEN 1 AND 50),
    -- Optional link to an OKR
    okr_id UUID REFERENCES okrs(id) ON DELETE SET NULL,
    settings JSONB NOT NULL DEFAULT '{}'::jsonb,
    archived_at TIMESTAMPTZ,
    created_by_type TEXT NOT NULL DEFAULT 'human' CHECK (created_by_type IN ('human', 'agent', 'system')),
    created_by_id TEXT NOT NULL,
    created_at TIMESTAMPTZ NOT NULL DEFAULT NOW(),
    updated_at TIMESTAMPTZ NOT NULL DEFAULT NOW(),
    UNIQUE (tenant_id, key)
);

CREATE INDEX IF NOT EXISTS idx_boards_tenant ON boards(tenant_id) WHERE archived_at IS NULL;
CREATE INDEX IF NOT EXISTS idx_boards_workspace ON boards(tenant_id, workspace_id);
CREATE INDEX IF NOT EXISTS idx_boards_forgejo_repo ON boards(tenant_id, default_forgejo_repo)
    WHERE default_forgejo_repo IS NOT NULL;

CREATE TABLE IF NOT EXISTS board_columns (
    id UUID PRIMARY KEY DEFAULT gen_random_uuid(),
    board_id UUID NOT NULL REFERENCES boards(id) ON DELETE CASCADE,
    tenant_id TEXT NOT NULL,
    slug TEXT NOT NULL CHECK (slug ~ '^[a-z0-9][a-z0-9_-]{0,63}$'),
    name TEXT NOT NULL CHECK (length(trim(name)) BETWEEN 1 AND 64),
    category TEXT NOT NULL CHECK (category IN (
        'backlog', 'ready', 'in_progress', 'in_review',
        'changes_requested', 'blocked', 'done', 'cancelled'
    )),
    position INTEGER NOT NULL CHECK (position >= 0),
    wip_limit INTEGER CHECK (wip_limit IS NULL OR wip_limit > 0),
    is_default_entry BOOLEAN NOT NULL DEFAULT false,
    created_at TIMESTAMPTZ NOT NULL DEFAULT NOW(),
    updated_at TIMESTAMPTZ NOT NULL DEFAULT NOW(),
    UNIQUE (board_id, slug),
    UNIQUE (board_id, position)
);

CREATE INDEX IF NOT EXISTS idx_board_columns_board ON board_columns(board_id, position);

CREATE TABLE IF NOT EXISTS tickets (
    id UUID PRIMARY KEY DEFAULT gen_random_uuid(),
    tenant_id TEXT NOT NULL,
    board_id UUID NOT NULL REFERENCES boards(id) ON DELETE CASCADE,
    column_id UUID NOT NULL REFERENCES board_columns(id) ON DELETE RESTRICT,
    workspace_id TEXT REFERENCES workspaces(id) ON DELETE SET NULL,
    -- Human-readable key, e.g. ENG-42
    ticket_number BIGINT NOT NULL CHECK (ticket_number > 0),
    ticket_key TEXT NOT NULL,
    -- Hierarchy & delegation guardrails
    parent_ticket_id UUID REFERENCES tickets(id) ON DELETE SET NULL,
    root_ticket_id UUID REFERENCES tickets(id) ON DELETE SET NULL,
    spawn_depth INTEGER NOT NULL DEFAULT 0 CHECK (spawn_depth >= 0 AND spawn_depth <= 16),
    -- Core work specification
    ticket_type TEXT NOT NULL DEFAULT 'task'
        CHECK (ticket_type IN ('epic', 'story', 'task', 'bug', 'chore', 'review')),
    title TEXT NOT NULL CHECK (length(trim(title)) BETWEEN 1 AND 300),
    description TEXT NOT NULL DEFAULT '',
    acceptance_criteria JSONB NOT NULL DEFAULT '[]'::jsonb,
    -- Untrusted external text (e.g. Forgejo issue body) kept separate from trusted prompt instructions
    external_context JSONB NOT NULL DEFAULT '{}'::jsonb,
    priority INTEGER NOT NULL DEFAULT 2 CHECK (priority BETWEEN 0 AND 4), -- 0=P0 Critical .. 4=P4 Low
    rank DOUBLE PRECISION NOT NULL DEFAULT 1000.0, -- Fractional index for manual drag-and-drop ordering
    labels TEXT[] NOT NULL DEFAULT '{}',
    custom_fields JSONB NOT NULL DEFAULT '{}'::jsonb,
    -- Agent routing constraints (compatible with rust-api/src/routing & claim_next_task_run_extended)
    target_agent_name TEXT,
    target_worker_id TEXT,
    worker_personality TEXT,
    required_capabilities JSONB NOT NULL DEFAULT '[]'::jsonb,
    model_ref TEXT,
    preferred_session_id TEXT,
    -- Claim & lease ownership (fenced by claim_epoch)
    assignee_type TEXT CHECK (assignee_type IN ('human', 'agent')),
    assignee_id TEXT,
    claimed_by_worker_id TEXT,
    claimed_by_agent_id TEXT,
    claim_role TEXT CHECK (claim_role IN ('triage', 'prepare', 'implement', 'review', 'fix', 'remediate', 'verify')),
    claim_epoch BIGINT NOT NULL DEFAULT 0 CHECK (claim_epoch >= 0),
    claim_attempts INTEGER NOT NULL DEFAULT 0 CHECK (claim_attempts >= 0),
    claim_lease_expires_at TIMESTAMPTZ,
    active_task_id TEXT REFERENCES tasks(id) ON DELETE SET NULL,
    -- Blocking & lifecycle metadata
    blocked_reason TEXT,
    due_at TIMESTAMPTZ,
    started_at TIMESTAMPTZ,
    completed_at TIMESTAMPTZ,
    -- Provenance & deduplication
    idempotency_key TEXT,
    created_by_type TEXT NOT NULL CHECK (created_by_type IN ('human', 'agent', 'system', 'forgejo_webhook')),
    created_by_id TEXT NOT NULL,
    provenance JSONB NOT NULL DEFAULT '{}'::jsonb,
    -- Optimistic concurrency version
    version BIGINT NOT NULL DEFAULT 1 CHECK (version > 0),
    created_at TIMESTAMPTZ NOT NULL DEFAULT NOW(),
    updated_at TIMESTAMPTZ NOT NULL DEFAULT NOW(),
    UNIQUE (board_id, ticket_number),
    UNIQUE (tenant_id, ticket_key)
);

CREATE UNIQUE INDEX IF NOT EXISTS idx_tickets_idempotency
    ON tickets(tenant_id, board_id, idempotency_key)
    WHERE idempotency_key IS NOT NULL;
CREATE INDEX IF NOT EXISTS idx_tickets_board_col_rank
    ON tickets(tenant_id, board_id, column_id, priority ASC, rank ASC, created_at ASC);
CREATE INDEX IF NOT EXISTS idx_tickets_claim_ready
    ON tickets(tenant_id, board_id, target_agent_name, priority ASC, created_at ASC)
    WHERE claimed_by_worker_id IS NULL;
CREATE INDEX IF NOT EXISTS idx_tickets_lease_expiry
    ON tickets(claim_lease_expires_at)
    WHERE claim_lease_expires_at IS NOT NULL;
CREATE INDEX IF NOT EXISTS idx_tickets_parent ON tickets(parent_ticket_id) WHERE parent_ticket_id IS NOT NULL;
CREATE INDEX IF NOT EXISTS idx_tickets_labels_gin ON tickets USING GIN (labels);
CREATE INDEX IF NOT EXISTS idx_tickets_capabilities_gin ON tickets USING GIN (required_capabilities);

CREATE TABLE IF NOT EXISTS ticket_dependencies (
    tenant_id TEXT NOT NULL,
    source_ticket_id UUID NOT NULL REFERENCES tickets(id) ON DELETE CASCADE,
    target_ticket_id UUID NOT NULL REFERENCES tickets(id) ON DELETE CASCADE,
    relation_type TEXT NOT NULL CHECK (relation_type IN ('blocks', 'relates_to', 'duplicates')),
    created_by_type TEXT NOT NULL CHECK (created_by_type IN ('human', 'agent', 'system')),
    created_by_id TEXT NOT NULL,
    created_at TIMESTAMPTZ NOT NULL DEFAULT NOW(),
    PRIMARY KEY (source_ticket_id, target_ticket_id, relation_type),
    CHECK (source_ticket_id <> target_ticket_id)
);

CREATE INDEX IF NOT EXISTS idx_ticket_deps_target
    ON ticket_dependencies(tenant_id, target_ticket_id, relation_type);

CREATE TABLE IF NOT EXISTS ticket_task_links (
    id UUID PRIMARY KEY DEFAULT gen_random_uuid(),
    tenant_id TEXT NOT NULL,
    ticket_id UUID NOT NULL REFERENCES tickets(id) ON DELETE CASCADE,
    task_id TEXT NOT NULL REFERENCES tasks(id) ON DELETE CASCADE,
    run_id TEXT,
    claim_epoch BIGINT NOT NULL DEFAULT 0,
    role TEXT NOT NULL CHECK (role IN ('triage', 'prepare', 'implement', 'review', 'fix', 'remediate', 'verify')),
    agent_id TEXT,
    worker_id TEXT,
    status TEXT NOT NULL DEFAULT 'queued',
    summary TEXT,
    created_at TIMESTAMPTZ NOT NULL DEFAULT NOW(),
    completed_at TIMESTAMPTZ,
    UNIQUE (ticket_id, task_id)
);

CREATE INDEX IF NOT EXISTS idx_ticket_task_links_ticket ON ticket_task_links(tenant_id, ticket_id, created_at DESC);
CREATE INDEX IF NOT EXISTS idx_ticket_task_links_task ON ticket_task_links(task_id);

CREATE TABLE IF NOT EXISTS ticket_forgejo_links (
    id UUID PRIMARY KEY DEFAULT gen_random_uuid(),
    tenant_id TEXT NOT NULL,
    ticket_id UUID NOT NULL REFERENCES tickets(id) ON DELETE CASCADE,
    repository TEXT NOT NULL, -- owner/repo
    link_type TEXT NOT NULL CHECK (link_type IN ('issue', 'pull_request', 'branch', 'commit')),
    external_number BIGINT CHECK (external_number IS NULL OR external_number > 0),
    branch_name TEXT,
    head_sha TEXT,
    base_branch TEXT,
    external_url TEXT,
    -- Cached live state projected from Forgejo webhooks & verified snapshots
    remote_state TEXT NOT NULL DEFAULT 'open'
        CHECK (remote_state IN ('open', 'draft', 'closed', 'merged', 'deleted')),
    is_draft BOOLEAN NOT NULL DEFAULT false,
    mergeable BOOLEAN,
    ci_state TEXT NOT NULL DEFAULT 'unknown'
        CHECK (ci_state IN ('unknown', 'pending', 'success', 'failure', 'error')),
    ci_checks JSONB NOT NULL DEFAULT '[]'::jsonb,
    review_verdict TEXT NOT NULL DEFAULT 'pending'
        CHECK (review_verdict IN ('pending', 'approved', 'changes_requested', 'blocked')),
    merge_commit_sha TEXT,
    -- Optional link to existing native Forgejo workflow tables
    forgejo_delivery_key TEXT,
    forgejo_remote_task_id BIGINT,
    last_synced_at TIMESTAMPTZ NOT NULL DEFAULT NOW(),
    created_at TIMESTAMPTZ NOT NULL DEFAULT NOW(),
    updated_at TIMESTAMPTZ NOT NULL DEFAULT NOW()
);

CREATE UNIQUE INDEX IF NOT EXISTS idx_ticket_fg_unique_number
    ON ticket_forgejo_links(tenant_id, repository, link_type, external_number)
    WHERE external_number IS NOT NULL;
CREATE UNIQUE INDEX IF NOT EXISTS idx_ticket_fg_unique_branch
    ON ticket_forgejo_links(tenant_id, repository, branch_name)
    WHERE link_type = 'branch' AND branch_name IS NOT NULL;
CREATE INDEX IF NOT EXISTS idx_ticket_fg_ticket ON ticket_forgejo_links(tenant_id, ticket_id);
CREATE INDEX IF NOT EXISTS idx_ticket_fg_repo_pr
    ON ticket_forgejo_links(tenant_id, repository, external_number)
    WHERE link_type = 'pull_request';

CREATE TABLE IF NOT EXISTS ticket_comments (
    id UUID PRIMARY KEY DEFAULT gen_random_uuid(),
    tenant_id TEXT NOT NULL,
    ticket_id UUID NOT NULL REFERENCES tickets(id) ON DELETE CASCADE,
    author_type TEXT NOT NULL CHECK (author_type IN ('human', 'agent', 'system', 'forgejo_webhook')),
    author_id TEXT NOT NULL,
    comment_kind TEXT NOT NULL DEFAULT 'comment'
        CHECK (comment_kind IN ('comment', 'handoff', 'review_summary', 'blocker', 'system')),
    body TEXT NOT NULL CHECK (length(body) BETWEEN 1 AND 65536),
    structured_payload JSONB NOT NULL DEFAULT '{}'::jsonb,
    -- Echo suppression when synced with Forgejo comments
    forgejo_comment_id BIGINT,
    created_at TIMESTAMPTZ NOT NULL DEFAULT NOW(),
    updated_at TIMESTAMPTZ NOT NULL DEFAULT NOW()
);

CREATE UNIQUE INDEX IF NOT EXISTS idx_ticket_comments_fg_id
    ON ticket_comments(tenant_id, ticket_id, forgejo_comment_id)
    WHERE forgejo_comment_id IS NOT NULL;
CREATE INDEX IF NOT EXISTS idx_ticket_comments_ticket ON ticket_comments(tenant_id, ticket_id, created_at ASC);

CREATE TABLE IF NOT EXISTS ticket_events (
    seq BIGSERIAL PRIMARY KEY,
    tenant_id TEXT NOT NULL,
    board_id UUID NOT NULL REFERENCES boards(id) ON DELETE CASCADE,
    ticket_id UUID NOT NULL REFERENCES tickets(id) ON DELETE CASCADE,
    event_type TEXT NOT NULL,
    actor_type TEXT NOT NULL CHECK (actor_type IN ('human', 'agent', 'system', 'forgejo_webhook')),
    actor_id TEXT NOT NULL,
    claim_epoch BIGINT,
    dedupe_key TEXT,
    payload JSONB NOT NULL DEFAULT '{}'::jsonb,
    created_at TIMESTAMPTZ NOT NULL DEFAULT NOW()
);

CREATE UNIQUE INDEX IF NOT EXISTS idx_ticket_events_dedupe
    ON ticket_events(tenant_id, ticket_id, dedupe_key)
    WHERE dedupe_key IS NOT NULL;
CREATE INDEX IF NOT EXISTS idx_ticket_events_board_seq ON ticket_events(tenant_id, board_id, seq ASC);
CREATE INDEX IF NOT EXISTS idx_ticket_events_ticket_seq ON ticket_events(tenant_id, ticket_id, seq DESC);

CREATE TABLE IF NOT EXISTS board_automation_rules (
    id UUID PRIMARY KEY DEFAULT gen_random_uuid(),
    tenant_id TEXT NOT NULL,
    board_id UUID NOT NULL REFERENCES boards(id) ON DELETE CASCADE,
    name TEXT NOT NULL CHECK (length(trim(name)) BETWEEN 1 AND 128),
    enabled BOOLEAN NOT NULL DEFAULT true,
    trigger_event TEXT NOT NULL CHECK (trigger_event IN (
        'ticket.created', 'ticket.unblocked', 'ticket.handed_off',
        'forgejo.issue_opened', 'forgejo.pr_opened', 'forgejo.pr_ready_for_review',
        'forgejo.ci_passed', 'forgejo.ci_failed',
        'forgejo.review_approved', 'forgejo.review_changes_requested',
        'forgejo.pr_merged', 'forgejo.pr_closed'
    )),
    conditions JSONB NOT NULL DEFAULT '{}'::jsonb,
    actions JSONB NOT NULL DEFAULT '[]'::jsonb,
    created_at TIMESTAMPTZ NOT NULL DEFAULT NOW(),
    updated_at TIMESTAMPTZ NOT NULL DEFAULT NOW()
);

CREATE INDEX IF NOT EXISTS idx_board_rules_board_trigger
    ON board_automation_rules(tenant_id, board_id, trigger_event)
    WHERE enabled = true;
```

### 4.2 Migration `175_agent_boards_rls.sql`

Follows the exact pattern of `024_okr_rls.sql` and `docs/operations/rls.md`, but **fails closed** on non-null `tenant_id` rows:
- Enable and force RLS (`ENABLE ROW LEVEL SECURITY`, `FORCE ROW LEVEL SECURITY`) on all 9 tables: `boards`, `board_columns`, `tickets`, `ticket_dependencies`, `ticket_task_links`, `ticket_forgejo_links`, `ticket_comments`, `ticket_events`, `board_automation_rules`.
- Every table carries `tenant_id TEXT NOT NULL` directly, avoiding expensive subquery joins in RLS predicates:
  ```sql
  CREATE POLICY tenant_isolation_tickets ON tickets
      FOR ALL
      USING (tenant_id = get_current_tenant_id())
      WITH CHECK (tenant_id = get_current_tenant_id());

  CREATE POLICY admin_bypass_tickets ON tickets
      FOR ALL
      TO a2a_admin
      USING (true)
      WITH CHECK (true);
  ```
- Extend `codetether-db-diagnostics --rls-status` to include the new board tables in its catalog verification report.

### 4.3 Transactional Ticket Claiming SQL Contract

Atomic claim (both explicit `ticket_claim(ticket_id)` and pull-next `claim_next_ticket(board_id, ...)`) executes in a single PostgreSQL transaction:

1. **Candidate Selection:**
   ```sql
   SELECT t.id, t.column_id, c.category, t.claim_epoch, t.claim_attempts
   FROM tickets t
   JOIN board_columns c ON c.id = t.column_id
   JOIN boards b ON b.id = t.board_id
   WHERE t.tenant_id = $tenant_id
     AND t.board_id = $board_id
     AND c.category = ANY($allowed_categories) -- e.g. ['ready', 'changes_requested'] or ['in_review']
     AND (t.claimed_by_worker_id IS NULL OR t.claim_lease_expires_at < NOW())
     AND t.claim_attempts < b.max_claim_attempts
     -- Unresolved 'blocks' dependencies prevent claiming
     AND NOT EXISTS (
       SELECT 1
       FROM ticket_dependencies d
       JOIN tickets blocker ON blocker.id = d.source_ticket_id
       JOIN board_columns bc ON bc.id = blocker.column_id
       WHERE d.target_ticket_id = t.id
         AND d.relation_type = 'blocks'
         AND bc.category NOT IN ('done', 'cancelled')
     )
     -- Agent name, worker locality, capability, and model routing filters
     AND (t.target_agent_name IS NULL OR t.target_agent_name = '' OR t.target_agent_name = $agent_name)
     AND (t.required_capabilities = '[]'::jsonb OR $worker_capabilities @> t.required_capabilities)
     AND (t.model_ref IS NULL OR t.model_ref = '' OR t.model_ref = ANY($models_supported))
   ORDER BY t.priority ASC, t.rank ASC, t.created_at ASC, t.id ASC
   LIMIT 1
   FOR UPDATE OF t SKIP LOCKED;
   ```
2. **WIP Limit Verification:** Lock the destination column (`in_progress`) row (`SELECT wip_limit FROM board_columns WHERE id = $dest_col FOR UPDATE`) and verify active count `< wip_limit` (if set).
3. **Mutation + Task Materialization:**
   - Update `tickets`: set `column_id = $dest_col` (when transitioning from `ready`/`changes_requested`), `claimed_by_worker_id`, `claimed_by_agent_id`, `claim_role`, `claim_epoch = claim_epoch + 1`, `claim_attempts = claim_attempts + 1`, `claim_lease_expires_at = NOW() + make_interval(secs => $lease_seconds)`, `started_at = COALESCE(started_at, NOW())`, `version = version + 1`.
   - Insert durable `tasks` and `task_runs` rows with lease pre-bound to `$worker_id` and metadata containing `ticket_id`, `ticket_key`, `board_id`, `claim_epoch`, `forgejo_repo`, `forgejo_branch`, `forgejo_pr_number`, and `resume_session_id` (if `preferred_session_id` is set and worker owns it).
   - Insert `ticket_task_links` and `ticket_events` (`ticket.claimed`).
4. **Commit & Broadcast:** Publish `ticket.claimed` event to Board SSE stream and `WorkerStreams`.

---

## 5. API Specifications

All REST endpoints are hosted by `rust-api` under `/v1/`, require authenticated Keycloak JWT, API key, or SPIFFE SVID, enforce OPA middleware, and set `app.current_tenant_id` before any query.

### 5.1 REST API Endpoints

#### Boards & Columns
| Method | Path | Permission | Purpose |
|---|---|---|---|
| `POST` | `/v1/boards` | `boards:write` | Create a board with default or custom columns & default Forgejo automation rules. |
| `GET` | `/v1/boards` | `boards:read` | List tenant boards (filter by `workspace_id`, `forgejo_repo`, `archived`). |
| `GET` | `/v1/boards/{board_id}` | `boards:read` | Fetch board configuration, ordered columns, WIP counts, and automation rules. |
| `PATCH` | `/v1/boards/{board_id}` | `boards:write` | Update board settings, guardrails, default Forgejo repo, or sync mode. |
| `DELETE` | `/v1/boards/{board_id}` | `boards:delete` | Archive (soft-delete) a board. |
| `PUT` | `/v1/boards/{board_id}/columns` | `boards:write` | Reorder, rename, add, or update WIP limits on columns (validates at least one `ready` and one `done` column). |
| `GET` | `/v1/boards/{board_id}/events` | `boards:read` | **SSE stream** of live board/ticket events with `Last-Event-ID` (`ticket_events.seq`) replay support. |

#### Tickets, Dependencies & Comments
| Method | Path | Permission | Purpose |
|---|---|---|---|
| `POST` | `/v1/boards/{board_id}/tickets` | `tickets:write` | Create a ticket (supports `idempotency_key`, `parent_ticket_id`, `blocked_by`, routing fields, optional Forgejo issue mirror). |
| `GET` | `/v1/boards/{board_id}/tickets` | `tickets:read` | Query tickets with filters (`column_id`, `category`, `assignee_id`, `target_agent_name`, `capability`, `label`, `priority`, `claimable_only`, `forgejo_pr`, `q`) and cursor pagination. |
| `GET` | `/v1/tickets/{ticket_id_or_key}` | `tickets:read` | Fetch full ticket detail including dependencies, linked tasks/runs, Forgejo PR/CI/review links, and recent comments. |
| `PATCH` | `/v1/tickets/{ticket_id_or_key}` | `tickets:write` | Update metadata, description, acceptance criteria, priority, labels, rank, routing hints (requires `version` / `If-Match` for optimistic concurrency). |
| `POST` | `/v1/tickets/{ticket_id_or_key}/transition` | `tickets:write` | Move ticket to a target column/category (enforces WIP limit, blocker constraints, and optional `claim_epoch` fencing). |
| `POST` | `/v1/tickets/{ticket_id_or_key}/dependencies` | `tickets:write` | Add `blocks` / `relates_to` / `duplicates` edge (runs cycle detection; auto-moves target to `blocked` if blocker is open). |
| `DELETE` | `/v1/tickets/{ticket_id_or_key}/dependencies/{dep_ticket_id}` | `tickets:write` | Remove dependency edge (re-evaluates unblock status). |
| `POST` | `/v1/tickets/{ticket_id_or_key}/comments` | `tickets:write` | Add comment or structured handoff note; optionally mirror to linked Forgejo issue/PR. |

#### Agent Claiming, Heartbeats, Handoff & Forgejo Links
| Method | Path | Permission | Purpose |
|---|---|---|---|
| `POST` | `/v1/tickets/{ticket_id_or_key}/claim` | `tickets:claim` | Atomically claim a specific ticket, acquire fenced lease, and materialize a linked `task` + `task_run`. |
| `POST` | `/v1/boards/{board_id}/tickets/claim-next` | `tickets:claim` | Pull-based atomic claim of the highest-priority ready, unblocked ticket matching caller's agent name, capabilities, and supported models. |
| `POST` | `/v1/tickets/{ticket_id_or_key}/heartbeat` | `tickets:claim` | Renew `claim_lease_expires_at` (requires matching `claim_epoch` and `worker_id`) and optionally report progress note. |
| `POST` | `/v1/tickets/{ticket_id_or_key}/release` | `tickets:claim` | Voluntarily release claim back to `ready` or `blocked` (requires matching `claim_epoch`). |
| `POST` | `/v1/tickets/{ticket_id_or_key}/handoff` | `tickets:claim` | Atomic handoff from current agent to another agent/role (`in_review`, `changes_requested`, or `ready`), updating routing hints and posting structured handoff comment. |
| `POST` | `/v1/tickets/{ticket_id_or_key}/forgejo-links` | `tickets:write` | Attach an existing Forgejo issue/PR/branch or request outbound Forgejo issue/PR binding (validated against enrolled repositories). |

#### Example: Create Ticket Request (`POST /v1/boards/{board_id}/tickets`)
```json
{
  "idempotency_key": "plan-okr-42-step-3",
  "ticket_type": "task",
  "title": "Implement claim-epoch fencing on Forgejo review handoff",
  "description": "Ensure review completion validates claim_epoch before transitioning ticket state.",
  "acceptance_criteria": [
    "Stale claim_epoch returns 409 Conflict",
    "Unit and Postgres wire tests pass offline"
  ],
  "priority": 1,
  "labels": ["rust-api", "forgejo"],
  "parent_ticket_id": "8e1c8c38-0f12-4c9a-9f8e-1f6d7a012345",
  "blocked_by": ["ENG-40"],
  "column_slug": "ready",
  "routing": {
    "workspace_id": "ws-codetether-core",
    "target_agent_name": "rust-implementer",
    "required_capabilities": ["persistent-workspace", "rust"],
    "model_ref": "anthropic/claude-sonnet-4"
  },
  "forgejo": {
    "repository": "riley/A2A-Server-MCP",
    "mirror_issue": false
  }
}
```

#### Example: Claim Response (`POST /v1/tickets/ENG-42/claim`)
```json
{
  "ticket_id": "c45f6f74-2c13-4b88-90ae-9a4b71a0e812",
  "ticket_key": "ENG-42",
  "claim_epoch": 1,
  "claim_role": "implement",
  "lease_expires_at": "2026-11-25T22:56:35Z",
  "task_id": "task_01J...",
  "run_id": "run_01J...",
  "workspace_id": "ws-codetether-core",
  "forgejo": {
    "repository": "riley/A2A-Server-MCP",
    "suggested_branch": "codetether/ticket-eng-42",
    "linked_issue": null,
    "linked_pr": null
  },
  "execution_context": {
    "title": "Implement claim-epoch fencing on Forgejo review handoff",
    "description": "...",
    "acceptance_criteria": ["..."],
    "external_context_untrusted": {}
  }
}
```

### 5.2 MCP Tool Surface (for Autonomous Agents)

Implemented in `rust-api/src/postgres/mcp_boards.rs` following the exact static JSON-Schema + `additionalProperties: false` + OPA authorization pattern of `mcp_send_to_agent.rs` and `mcp_agent_discovery.rs`:

| MCP Tool Name | Required Permission | Purpose & Key Arguments |
|---|---|---|
| `board_list` | `boards:read` | List tenant boards and column summaries (`workspace_id?`). |
| `board_get` | `boards:read` | Fetch board columns, WIP counts, and routing defaults (`board_id` or `board_key`). |
| `ticket_create` | `tickets:write` | Create a ticket for another agent or backlog (`board_key`, `title`, `description`, `acceptance_criteria?`, `priority?`, `ticket_type?`, `parent_ticket?`, `blocked_by?`, `target_agent_name?`, `required_capabilities?`, `model_ref?`, `workspace_id?`, `forgejo_repo?`, `idempotency_key?`). |
| `ticket_list` | `tickets:read` | Query board tickets (`board_key`, `category?`, `claimable_only?`, `target_agent_name?`, `labels?`, `parent_ticket?`, `limit?`). |
| `ticket_get` | `tickets:read` | Inspect ticket specification, dependencies, Forgejo PR/CI status, recent comments, and execution runs (`ticket` ID or key). |
| `ticket_claim` | `tickets:claim` | Claim a specific ticket or the next eligible ticket (`ticket?`, `board_key?`, `role?`, `lease_seconds?`, `capabilities?`). Returns `claim_epoch`, `task_id`, `run_id`, and Forgejo branch binding. |
| `ticket_heartbeat` | `tickets:claim` | Extend active lease and emit progress telemetry (`ticket`, `claim_epoch`, `progress_note?`). |
| `ticket_update` | `tickets:write` | Update ticket details, acceptance criteria, labels, or priority (`ticket`, `version`, ...). |
| `ticket_transition` | `tickets:write` | Move ticket to another column/category (`ticket`, `to_column`, `claim_epoch?`, `reason?`). |
| `ticket_handoff` | `tickets:claim` | Hand off ticket to another agent/role (`ticket`, `claim_epoch`, `to_column`, `target_agent_name?`, `required_capabilities?`, `summary`, `pr_number?`, `commit_sha?`, `verification_notes?`). |
| `ticket_release` | `tickets:claim` | Release active claim without completing (`ticket`, `claim_epoch`, `to_column` in `["ready", "blocked"]`, `reason`). |
| `ticket_comment` | `tickets:write` | Append a comment or review summary (`ticket`, `body`, `comment_kind?`, `mirror_to_forgejo?`). |
| `ticket_link_forgejo` | `tickets:write` | Bind a Forgejo PR, issue, branch, or commit to a ticket (`ticket`, `repository`, `link_type`, `external_number?`, `branch_name?`, `head_sha?`). |

**Strict Input Validation Rules (matching `mcp_send_to_agent.rs`):**
- Reject unknown properties (`additionalProperties: false`); never accept caller-supplied `tenant_id`, `claim_epoch` overrides on create, or `created_by_id` spoofing.
- Reject control characters (`char::is_control`) in keys, branch names, repo names, and agent names; cap description at 64 KiB and acceptance criteria at 50 items.
- Validate `workspace_id` ownership and `repository` enrollment before committing.

### 5.3 Worker Execution & A2A Integration (`codetether-agent`)

Per `docs/rust-agent-protocol-boundary.md`, no new agent session protocol is invented:
1. **Task Envelope Metadata:** When a ticket is claimed (or auto-dispatched), the created `tasks` row carries structured `metadata.board`:
   ```json
   {
     "board_id": "...",
     "ticket_id": "...",
     "ticket_key": "ENG-42",
     "claim_epoch": 1,
     "claim_role": "implement",
     "forgejo_repository": "riley/A2A-Server-MCP",
     "forgejo_branch": "codetether/ticket-eng-42",
     "forgejo_pr_number": null
   }
   ```
2. **Worker Pull Loop:** `codetether-agent` workers opt into board polling via `--board-claim` (or subscribe to `WorkerStreams` `ticket.ready` hints) and use the existing `codetether-a2a-worker-core` workspace/Git preparation pipeline to check out `codetether/ticket-<key>`, run the prompt, heartbeat both the `task_run` lease and `ticket` lease together, and report completion.
3. **Strict Session Resume:** When a ticket transitions to `changes_requested`, `tickets.preferred_session_id` records the authoring agent's session ID. Re-claiming attempts to route to the worker owning that session; if unavailable, the new worker explicitly starts a fresh session with the full PR diff and review comments rather than silently claiming to have resumed the original session.

---

## 6. Forgejo Integration Specification

### 6.1 Inbound Webhook Mapping (`POST /v1/webhooks/forgejo`)

Reuses `rust-api/src/forgejo/webhook.rs` HMAC-SHA256 verification, exact-body SHA-256 deduplication, and operator-configured repository enrollment (`CODETETHER_FORGEJO_WEBHOOK_FILE` & `CODETETHER_FORGEJO_PUBLICATION_FILE`). Routing and tenant ID are **never** read from webhook payloads.

| Forgejo Event & Action | Correlation Method | Board & Ticket Action |
|---|---|---|
| `issues.opened` / `issues.labeled` | Board with matching `default_forgejo_repo` and `forgejo_issue_sync_mode = 'bidirectional'` (plus trigger label/mention) | Upsert `ticket` + `ticket_forgejo_links(issue)`, store issue body in `external_context` (untrusted), set column to `backlog` or `ready`. |
| `pull_request.opened` / `reopened` / `synchronized` / `ready_for_review` | Match branch `codetether/ticket-<key>`, PR body `Ticket: <KEY>` / `CodeTether-Ticket-ID: <uuid>`, or linked issue `Closes #<N>` | Upsert `ticket_forgejo_links(pull_request)` with `head_sha`, `is_draft`, `remote_state`. If non-draft and ticket is `in_progress`/`changes_requested`/`ready`, transition to `in_review` and evaluate review automation rules. |
| `pull_request.converted_to_draft` | Existing `ticket_forgejo_links` | Set `is_draft = true`; transition back to `in_progress` if currently `in_review`. |
| `status` / commit check event | Match `(repository, head_sha)` in `ticket_forgejo_links` | Update `ci_state` & `ci_checks`. If all required checks pass, re-evaluate `merge_gate`; if a required check fails on an agent PR, emit `forgejo.ci_failed` automation trigger. |
| `pull_request_review.submitted` | Existing PR link | Update `review_verdict`: `APPROVED` triggers `forgejo.review_approved` (re-check `merge_gate`); `CHANGES_REQUESTED` transitions ticket to `changes_requested`, mirrors structured review summary as a `ticket_comment`, and wakes eligible coding agents. |
| `pull_request.closed` (`merged = true`) | Existing PR link | Set `remote_state = 'merged'`, store `merge_commit_sha`, transition ticket to `done`, release active lease, and run **Dependency Unblocker** on all `ticket_dependencies` where `source_ticket_id = ticket.id` and `relation_type = 'blocks'`. |
| `pull_request.closed` (`merged = false`) | Existing PR link | Set `remote_state = 'closed'`. If no other open PR is linked, transition ticket to `ready` (or `cancelled` per board rule) and emit event. |
| `issue_comment.created` | Existing issue/PR link | Parse optional slash commands (`/ct claim`, `/ct retry`, `/ct block`, `/ct priority P1`) from authorized Forgejo users; mirror non-echo comments to `ticket_comments`. |

### 6.2 Outbound Forgejo Actions & Echo Suppression

1. **PR Creation & Reuse:** Before an agent or native publisher creates a PR for a ticket, it checks `ticket_forgejo_links` and queries `forgejo::Client::find_open_pull_request(branch)` so lease expiries or retries update the existing branch/PR instead of creating duplicates.
2. **Merge Gate Enforcement:** Automatic PR merges triggered by board automation MUST pass `rust-api/src/forgejo/merge_gate::evaluate()`—requiring non-draft PR, exact branch/repo binding, all configured required CI checks green on current `head_sha`, complete non-duplicate review scan, and verified native owner approval (`forgejo_workflow_owner_reviews`).
3. **Outbound Comment/Issue Mirroring:** Comments mirrored from CodeTether to Forgejo record the returned `forgejo_comment_id` in `ticket_comments` and include a hidden HTML marker (`<!-- codetether-event:<uuid> -->`). Inbound webhooks carrying a known `forgejo_comment_id` or marker are ignored as echoes.
4. **Reconciliation Worker:** A bounded periodic reconciler (every 5 minutes for active `in_progress`/`in_review`/`changes_requested` tickets with Forgejo links) polls `forgejo::Client::pull_request()` and commit statuses to heal any missed webhook deliveries.

---

## 7. Security, Authorization & Delegation Guardrails

### 7.1 OPA RBAC Permissions (`policies/data.json` & `policies/authz.rego`)

Add the following permissions to `policies/data.json`:

| Permission | Description | Roles Granted |
|---|---|---|
| `boards:read` | View boards, columns, automation rules, and SSE streams | `admin`, `operator`, `editor`, `viewer`, `a2a-agent` (+ inherited roles) |
| `boards:write` | Create/update boards, columns, and automation rules | `admin`, `operator`, `editor` |
| `boards:delete` | Archive/delete boards | `admin`, `operator` |
| `tickets:read` | View tickets, dependencies, comments, events, and Forgejo links | `admin`, `operator`, `editor`, `viewer`, `a2a-agent` |
| `tickets:write` | Create, edit, transition, comment on, and link tickets | `admin`, `operator`, `editor`, `a2a-agent` |
| `tickets:claim` | Claim, heartbeat, release, and hand off tickets | `admin`, `operator`, `editor`, `a2a-agent` |
| `tickets:delete` | Delete/cancel tickets | `admin`, `operator`, `editor` |

API key default scopes remain unchanged (`tasks:read`, `tasks:write`); board/ticket scopes are opt-in when minting scoped API keys.

### 7.2 Autonomous Agent Safety Controls

1. **Cycle Detection:** On `POST /v1/tickets/{id}/dependencies` with `relation_type = 'blocks'`, execute a bounded recursive CTE (`MAX_DEPTH = 64`) checking whether `target_ticket_id` can already reach `source_ticket_id` via `blocks` edges. If reachable (or depth limit exceeded), reject with `409 Conflict` (`dependency_cycle`).
2. **Spawn Depth & Fan-Out Limits:**
   - When an agent creates a child ticket (`parent_ticket_id` set), compute `spawn_depth = parent.spawn_depth + 1` and `root_ticket_id = COALESCE(parent.root_ticket_id, parent.id)`.
   - Reject with `422 Unprocessable Entity` if `spawn_depth > board.max_spawn_depth` or sibling count `>= board.max_children_per_ticket`.
3. **Rate Limiting & FinOps Guard:**
   - Enforce per-agent creation quota (default: 30 tickets/hour per `created_by_id` per tenant, configurable).
   - Before materializing a `task_run` during `ticket_claim` or auto-dispatch, invoke `finops_guard` to verify tenant token/spend budget is not exhausted.
4. **Lease Fencing:** Every state-mutating worker operation (`heartbeat`, `release`, `handoff`, task completion callback) must present the current `claim_epoch`. Stale workers receive `409 Conflict` (`stale_claim_epoch`) and must abort local work.
5. **Untrusted Content Containment:** Forgejo issue/PR/comment content ingested via webhooks is persisted strictly in `tickets.external_context` and `ticket_comments` with `author_type = 'forgejo_webhook'`. When rendering worker prompts, `rust-api` wraps untrusted content with explicit data-only fences and never promotes untrusted Forgejo labels/text into `model_ref`, `target_worker_id`, or `workspace_id`.

---

## 8. Dashboard UI Requirements (`web/`)

Implemented in `web/src/app/(dashboard)/dashboard/boards/` and added to `DashboardNavigation.tsx` (in `primaryRoutes` alongside `/dashboard/tasks`).

### 8.1 Views & Components
1. **Board Switcher & Header (`/dashboard/boards`, `/dashboard/boards/[boardKey]`):**
   - Workspace & board selector, Forgejo repo badge, quick search, filter bar (assignee, agent/capability, label, priority, PR state, blocked-only, claimable-only), and view tabs: **Kanban**, **Table/Backlog**, **Dependency Graph**, **Board Settings**.
2. **Kanban View:**
   - Horizontally scrollable columns with live item count and WIP limit indicator (amber warning at limit, red on admin override).
   - Optional swimlane grouping: None, Assignee/Agent, Priority, Parent Epic, Forgejo Repo.
   - Drag-and-drop card reordering (fractional `rank`) and cross-column transitions via `PATCH`/`POST /transition` with optimistic UI and rollback on `409` (WIP limit or unresolved blocker).
   - **Ticket Card Anatomy:**
     - Ticket key (`ENG-42`) + type icon + priority pill (`P0`–`P4`)
     - Title (2-line clamp) + label chips
     - Agent routing/claim badge (e.g., pulsing green dot + `rust-implementer · lease 8m` when claimed, or `Ready for: [rust]` when unclaimed)
     - Blocker badge (`Blocked by 2`) if unresolved `blocks` edges exist
     - **Forgejo PR Pill:** `#108` + live CI dot (green/amber/red) + review verdict icon (approved / changes requested) + direct link to Forgejo PR.
3. **Ticket Detail Drawer / Page (`/dashboard/boards/[boardKey]/[ticketKey]`):**
   - Editable title, markdown description, interactive acceptance-criteria checklist, priority, labels, and routing config (`target_agent_name`, `required_capabilities`, `model_ref`, `workspace_id`).
   - **Forgejo Panel:** Linked issue, branch name (copyable), PR card with live CI check breakdown, review verdicts, merge-gate readiness checklist, and one-click "Approve & Merge" (when human sign-off is required).
   - **Execution Runs Panel:** Chronological list of linked `tasks`/`task_runs` with role (`implement`, `review`, `fix`), worker ID, duration, status, and deep link to `/dashboard/sessions` live transcript.
   - **Dependencies & Sub-Tickets Panel:** Add/remove `blocks`/`blocked_by` links and create child sub-tickets.
   - **Activity & Handoff Feed:** Interleaved `ticket_comments` (highlighting structured agent handoffs) and `ticket_events` timeline.
4. **Real-Time Synchronization:**
   - Subscribes to `GET /v1/boards/{board_id}/events` via `EventSource` with automatic reconnect and `Last-Event-ID` replay; patches local state in place without full-page reloads.

---

## 9. Non-Functional Requirements & Observability

### 9.1 Performance & Reliability Targets
| Metric | Target |
|---|---|
| Board load (`GET /v1/boards/{id}/tickets`, up to 200 active cards) | p95 `< 150 ms` |
| Atomic `ticket_claim` / `claim-next` under 50 concurrent workers | p95 `< 100 ms`, `0` double-claims |
| SSE event fan-out latency (commit to client receive) | p95 `< 500 ms` |
| Forgejo webhook receipt commit (`POST /v1/webhooks/forgejo`) | p95 `< 150 ms` (async reconciliation after durable commit) |
| Stale lease reclamation lag | `< 60 s` past `claim_lease_expires_at` |

### 9.2 Metrics, Logging & Audit
- **Prometheus Metrics:**
  - `codetether_board_tickets_total{board,category}` (gauge)
  - `codetether_board_claim_attempts_total{result="claimed|empty|wip_limit|blocked|conflict"}` (counter)
  - `codetether_board_lease_expirations_total{board}` (counter)
  - `codetether_board_forgejo_sync_total{event,result}` (counter)
  - `codetether_board_ticket_cycle_time_seconds{board,type}` (histogram: `started_at` → `completed_at`)
- **Structured Audit:** All mutations write to `ticket_events` with `actor_type`, `actor_id`, `claim_epoch`, and `dedupe_key`. Sensitive prompts, tokens, or private transcripts are never placed in `ticket_events` or SSE payloads.

### 9.3 Failure Modes & Degradation
- **Worker crash mid-ticket:** Lease expires → Reaper increments no extra state unless `claim_attempts >= max_claim_attempts` (in which case ticket moves to `blocked` with reason `max_attempts_exceeded` for human triage); otherwise returns ticket to `ready` while preserving any pushed branch/PR link for the next claimant.
- **Forgejo temporarily unreachable:** Board CRUD, claiming, and non-Forgejo agent handoffs continue unaffected. Outbound Forgejo mirrors queue retryable reconciliation intents; periodic reconciler converges PR/CI state upon recovery.
- **Duplicate webhook delivery:** Deduplicated by SHA-256 body digest (existing webhook layer) and `ticket_events.dedupe_key`.

---

## 10. Phased Implementation Plan

### Phase 1: Core Schema, RLS, OPA & REST API (`rust-api` + `policies`)
- Add migrations `174_agent_boards.sql` and `175_agent_boards_rls.sql`.
- Update `policies/data.json`, `policies/authz.rego`, and Rust policy route tables; pass `make policy-test`.
- Implement `rust-api/src/boards/` (domain types, DAG cycle check, fractional rank, state machine) and `rust-api/src/postgres/boards_*.rs` (CRUD, atomic `claim` / `claim-next`, `heartbeat`, `release`, `handoff`, dependency unblocker, lease reaper).
- Add Board SSE endpoint with `ticket_events.seq` cursor replay.

### Phase 2: MCP Tools & Agent Worker Integration (`rust-api` + `codetether-agent`)
- Implement the 13 `board_*` / `ticket_*` MCP tools in `rust-api/src/postgres/mcp_boards.rs` and register them in `mcp/dispatch.rs`.
- Wire `ticket_claim` to materialize `tasks` + `task_runs` with `metadata.board` and emit `WorkerStreams` wakeups.
- Add optional board-pull mode and coupled ticket-lease heartbeating to `codetether-agent`.

### Phase 3: Forgejo Bidirectional & PR Lifecycle Integration (`rust-api/src/forgejo/`)
- Extend webhook processor (`POST /v1/webhooks/forgejo`) to correlate PRs, reviews, commit statuses, merges, and slash commands to `ticket_forgejo_links` and execute `board_automation_rules`.
- Integrate `merge_gate::evaluate` and `forgejo_workflow_owner_reviews` for automated `in_review → done` transitions and downstream dependency unblocking.
- Add periodic Forgejo reconciliation worker and outbound issue/comment echo suppression.

### Phase 4: Next.js Dashboard UI (`web/`)
- Build `/dashboard/boards`, Kanban drag-and-drop view, Table/Backlog view, Dependency Graph view, Ticket Detail Drawer with live Forgejo PR/CI/review cards and linked agent session views, and real-time SSE synchronization.

---

## 11. Verification & Test Matrix

| Test Layer | Scope & Required Assertions | Command / Harness |
|---|---|---|
| **Policy & RBAC** | All 7 new permissions across `admin`, `operator`, `editor`, `viewer`, `a2a-agent`; denied cross-role mutations | `make policy-test` |
| **Rust Unit Tests** | Workflow transitions, DAG cycle detection, spawn-depth/fan-out limits, branch/PR trailer parsing, echo suppression, MCP schema validation | `cargo test --manifest-path rust-api/Cargo.toml --locked --offline` |
| **Postgres Wire & RLS Integration** | Multi-tenant RLS isolation (negative cross-tenant read/write), 50-worker concurrent `claim-next` stress test (0 double-claims), WIP-limit enforcement, blocker gating, `claim_epoch` fencing, lease expiry reclamation | `cargo test --manifest-path rust-api/Cargo.toml --locked --offline --test postgres_wire -- --ignored` |
| **Forgejo Fixture E2E** | Signed webhook intake → PR opened (`in_review`) → `CHANGES_REQUESTED` (`changes_requested`) → re-claim & fix → `APPROVED` + green CI → `merge_gate` merge → `done` → dependent ticket unblocks to `ready` | `rust-api` Forgejo fixture suite |
| **Dashboard E2E** | Board creation, drag-and-drop transition, blocked-card rejection toast, live SSE card movement when agent claims via API, Forgejo PR pill rendering | `web/` Playwright / Cypress suite |

### Rollout & Rollback
- **Rollout:** Ship migrations `174` & `175` first (strictly additive tables, zero impact on existing `tasks`/`forgejo_*` paths); enable board APIs and MCP tools behind `CODETETHER_BOARDS_ENABLED=true`; canary on one internal workspace/Forgejo repo before general availability.
- **Rollback:** Disable `CODETETHER_BOARDS_ENABLED=false` (stops board endpoints, MCP tool exposure, lease reaper, and Forgejo board webhook projections). Existing `tasks`, `task_runs`, and native Forgejo workflows continue operating without disruption; board tables remain intact for inspection.
