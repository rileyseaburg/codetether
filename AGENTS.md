# CodeTether Repository Instructions

CodeTether is an agent control plane: API, durable task routing, workers,
authorization, dashboard, and MCP/A2A integrations. This file governs this
repository, not every application that its workers operate on.

## Working agreement

- Follow the user's current scope and priority. A correction changes the relevant
  requirement; it does not discard unfinished deliverables or grant new access.
- Work directly. Do not spawn subagents, swarms, or parallel coding agents unless
  the user explicitly authorizes them. Existing service workers are a separate
  operational system, not permission to delegate the current task.
- Prefer native tools, installed CLIs, and established repository entrypoints.
  Do not create ad-hoc shell, Python, JavaScript, or TetherScript helper scripts.
  Do not evade a denied command by wrapping it or changing interpreters.
- Inspect applicable `AGENTS.md` and `AGENTS.override.md` files before editing.
  Read designated source files directly; do not substitute chat history for them.
  Honor any restriction on memory or prior-session access.
- Preserve existing staged, unstaged, and untracked work. Never reset, clean,
  stash, delete evidence, or overwrite another change merely to obtain a clean run.
- Make the smallest cohesive change. Keep transport, authorization, domain logic,
  and persistence responsibilities separate; follow the owning module's limits.
- Track every requested deliverable and its evidence. Do not create or change
  session goals or budgets without the user's explicit request.

## Repository map and sources of truth

| Area | Owner and entrypoint |
| --- | --- |
| Native control-plane API | `rust-api/`, its own `Cargo.toml` and [setup guide](rust-api/README.md) |
| Agent/worker runtime | `codetether-agent/` Git submodule; read its [instructions](codetether-agent/AGENTS.md) |
| Legacy server and orchestration | `a2a_server/`; inspect deployed revision before changing compatibility behavior |
| Dashboard, public web, auth routes | `web/`; [setup and validation](web/README.md), `web/package.json` |
| Authorization policy | `policies/`, role/permission data in `policies/data.json` |
| Deployment | `chart/a2a-server/`, `deploy/argocd/`, `deploy/local-workers/` |
| Protocol definitions | `specification/grpc/` and its Buf configuration |
| Documentation | [Documentation ownership](docs/README.md) and linked operational guides |
| Submodule locations/remotes | `.gitmodules`; inspect each repository independently |

There are **two separate Rust workspaces**. For control-plane commands use
`--manifest-path rust-api/Cargo.toml` from this root. For agent commands work in
`codetether-agent/` and obey its separate build restrictions. Do not assume the
monorepo root is a Cargo workspace or that all Rust code lives in the submodule.

### Migration is not deployment

The native API is standard-library-only, with its own startup, migrations,
identity configuration, and loopback transport constraints. Local development
uses it, but this does not establish that a deployed endpoint has cut over.
Legacy Python services and Temporal workflows may still own live operations.

Before changing a live system, identify its actual image/commit, entrypoint,
database, API routes, worker version, and configured routing. Do not deploy the
current dirty tree, replace a whole runtime to add one endpoint, or assume that
a route present in source is available in production.

## Development, builds, and ports

Read the current root `makefile` and the owning package configuration before
running a target. Some targets build, migrate, start workers, or publish artifacts;
their names alone are not evidence of their side effects.

| Root command | Intended use; check prerequisites first |
| --- | --- |
| `make dev` | Prepare local PostgreSQL if needed, then start the native API and web UI |
| `make dev-web` | Start only the web UI against its configured backend |
| `make dev-with-worker` | Start the development API/UI and an existing agent binary |
| `make run PORT=8003` | Build and run only the native API on the selected loopback port |
| `make dev-migrate` | Apply the native migration plan to the configured database |

- Run only commands authorized for the task. Request missing authorization once;
  retain it and any later constraints rather than repeatedly asking to proceed.
- Do not stop or restart the user's existing services, watchers, or compilers to
  free ports. Inspect listeners and choose supported isolated ports/state paths.
- Use the printed development URL. Web port, TLS certificate, Keycloak redirect
  URI, and Web Origin must agree; a redirect registered for one port covers no other.
- Inspect both primary and overriding environment files without exposing secrets.
  A development checkout does not prove that its database is a development DB.
- `make be`, `make fe`, and `make be-release` are application-specific workflows,
  not root CodeTether commands. In a worker's target repository, read that repo's
  instructions and Makefile; preserve existing development services there too.

## Behavior and validation

- Define the actor, outcome, boundaries, failures, and end-to-end acceptance
  scenarios before implementation. Persist independently verifiable work items.
- For software changes, observe a relevant failing test, implement the smallest
  fix, and rerun the focused checks. Record inability to run a test explicitly;
  do not replace missing system evidence with a mocked success claim.
- For documentation/configuration, use proportionate static checks and verify
  referenced paths and commands. Do not launch a full stack for a prose-only edit.
- Native API tests use its own manifest and `--locked --offline`, for example
  `cargo test --manifest-path rust-api/Cargo.toml --locked --offline --test routing`.
  See the [API checks](rust-api/README.md#checks) for suite dependencies and scope.
- Rego checks use `opa test policies/ -v`. Inspect Makefile policy wrappers before
  invoking them; never copy historical test counts or assume they are Rust-only.
- Web uses npm in `web/`. Select relevant commands from `web/package.json` and
  [web validation](web/README.md#validation); do not hand-edit its generated API
  client under `web/src/lib/api/generated/`.
- A green build does not establish correct business behavior. Readiness, worker
  registration, task execution, publication, and user-visible success are distinct.

## Identity, policy, and data

- Keycloak authenticates users/clients; SPIFFE authenticates workloads; OPA makes
  authorization decisions. Preserve tenant/workspace scoping at every boundary.
- Read `policies/data.json` and the relevant Rego rules for permissions, rather
  than assuming a role name grants every operation. Preserve fail-closed behavior.
- Use the configured secret manager or approved credential files. Never hardcode,
  print, commit, or put credentials in process arguments, reports, or artifacts.
  Do not search the filesystem for tokens or initiate an unnecessary login.
- Worker names, task metadata, and body IDs are routing inputs, not identity proof.
  Use the owning authenticated interface; do not impersonate another workload.
- Inspect schema and migration provenance together. A ledger row, especially a
  baseline entry, is not proof that the expected table or constraint exists.
- Use the owning migration/administrative workflow. Do not rewrite ledgers, task
  states, leases, or audit rows to make a broken workflow appear successful.
- Before a production mutation, identify the owner, exact target, authorization,
  preconditions, idempotency, recovery behavior, and observable success evidence.
  After an uncertain outcome, read back state before retrying.

## Forgejo and worker operations

Start with [durable intake/recovery](docs/operations/forgejo-inbox.md),
[native queue behavior](docs/operations/native-queue.md), and the
[legacy Temporal runbook](docs/operations/forgejo-temporal-orchestration.md).

- Use the installed Forgejo CLI where it supports the operation. Inspect its help
  and the API contract; report missing capabilities rather than inventing commands.
- Correlate repository/issue, native Forgejo task, execution task/run, workflow,
  worker, and timestamps. Distinguish queued, claimed, started, and terminal states.
- Trace a generic failure comment to its actual runtime diagnostic. A preparation
  timeout does not prove a clone crash; an active registry row does not prove a
  recent heartbeat. Report requested/resolved model IDs when diagnosing providers.
- Confirm the exact service and registered worker name before restarting. A
  general worker, Forgejo worker, and chat backend are not interchangeable.
- Check API compatibility, credential loading, port ownership, and repository
  hooks before releasing a backlog. Observe a bounded real task before scaling.
- Retain supported cancellation/retry controls and audit history. Do not blanket
  requeue failed work, bypass ownership checks, or start competing consumers.
- For "all issues," enumerate every page and retain total/unique counts and scope.
  Group duplicates only with evidence, preserving each issue's identity. An agent
  task marked completed or a duplicate label is not proof the underlying defect
  was fixed. Close issues only against verified resolution or explicit user policy.

## Git, cache gates, and releases

- Inspect the current diff, upstream, and outgoing commits. Stage/commit only the
  intended files; do not publish someone else's unpushed commits incidentally.
- Use CodeTether-managed worktree isolation when needed. Managed worktrees belong
  under `<workspace-root>/.codetether-worktrees/`; do not run `git worktree add`
  directly or use temporary/sibling directories to evade that policy.
- Keep repository-owned pre-commit, post-commit, and pre-push hooks intact. Never
  disable them, fake readiness receipts, or weaken cache checks to force a push.
- A hook may queue cache preparation and verify remote manifests without compiling
  a missing release binary. Read its implementation and actual result. A queued job
  or successful development build is not proof of an uploaded release cache.
- If an authorized build/publication is needed, use the owning repository's target
  and wait for its evidence before retrying the normal push. Protect running dev
  services and keep release artifacts tied to the exact source revision.
- Determine release/tag triggers and asset names from the current workflows in
  `.forgejo/workflows/`, `.github/workflows/`, and the agent submodule's workflows.
  Do not reuse obsolete `release-agent` targets, platform matrices, or version pins.
- Verify artifact checksums and binary versions before changing a service. Report
  the deployed image/commit and smoke-test result; a source change is not a rollout.

## Evidence and reporting

Label verification as **not-run**, **static/local**, **mocked local**,
**focused CI-like**, **live deployment/Argo**, or **real platform upload**.
Name the level with any claim of passing checks, validation, or deployment.

Report each deliverable as proven, pending, blocked, or not-run. Include exact
commands, exit status, relevant paths/IDs, and validation limits. Separate facts,
hypotheses, and confirmed causes; do not attribute every failure to the model.
Live proof needs the relevant namespace, app/job/pod or service, image/commit,
health/result, and URL/ID where applicable. Do not demand post-merge deployment
proof for a review-only request. Preserve evidence, including failures.

Keep incident-specific IPs, running versions, GPU occupancy, one-off task plans,
and historical avatar/upload notes out of this file. Store dated operational
evidence in the relevant runbook or artifact instead of presenting it as current
repository-wide instructions.