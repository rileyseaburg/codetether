# Agent Work Board: canary and rollback

Operator runbook; commands below are for an approved rollout, not proof of one.
Design: [ADR-0001](../adr/0001-agent-work-board-and-forgejo-integration.md)
and [TRD](../trd/agent-work-board-forgejo.md).

## Feature flag and prerequisites

- `boards.enabled: false` is the Helm default; it renders
  `CODETETHER_BOARDS_ENABLED="false"` in legacy and blue/green server containers.
- Opt in with `boards.enabled=true`; do not also set the flag through `env`,
  `envFromSecret`, or imported configuration. It is not a per-tenant switch.
- Record namespace, release, image digest, current values, traffic target and
  rollback owner. Back up PostgreSQL; use an isolated canary release/namespace
  with a test tenant and enrolled Forgejo test repository, not production traffic.
- Keep automatic dispatch, issue mirroring and auto-merge off initially.

## Rollout order

1. Keep the flag false. In the approved database maintenance context, run the
   release's prebuilt `codetether-migrate --json` with its securely supplied
   `DATABASE_URL`. The native runner requires local/socket or loopback access.
   It applies all pending bundled migrations, not just a selected range.
   Confirm the report lists migrations **174–180** as applied or already applied:
   core, tickets, relations, Forgejo, comments/events, RLS core and RLS links.
   Stop on failure; never drop tables or use legacy `--enable-rls` as a shortcut.
2. Load matching OPA policies and require `make policy-test` in the approved CI
   environment. Check `boards:read/write/delete` and
   `tickets:read/write/claim/delete` against `policies/data.json`, including
   denied roles and cross-tenant requests. Do not bypass OPA or forced RLS.
3. Deploy the API and policies flag-off first; check existing APIs remain healthy.
   Enable only the isolated canary release, then its test worker and dashboard.
   With blue/green, this flag affects legacy and BOTH colors within a release;
   an inactive color alone is not feature-flag isolation.
4. Exercise create board/ticket → claim → task/run link → PR → review → gated
   merge → done → dependent ready. Enable automation only after manual checks.
   Check concurrent claims, stale-epoch rejection, WIP/dependency enforcement,
   SSE reconnect/replay, webhook replay deduplication and cross-tenant denial.
5. Observe errors/latency, claim conflicts, lease expiry, event lag and Forgejo
   reconciliation against the flag-off baseline. Record IDs and evidence;
   promote API, workers and dashboard in that order only after all checks pass.

## Verification commands (operator substitutes recorded resource names)

```sh
kubectl -n "$NS" rollout status deployment/"$DEPLOYMENT" --timeout=120s
kubectl -n "$NS" get deployment "$DEPLOYMENT" -o yaml
kubectl -n "$NS" logs deployment/"$DEPLOYMENT" --since=10m
codetether-db-diagnostics --rls-status
curl --fail --silent --show-error -H "Authorization: Bearer $TOKEN" "$API/v1/boards"
```

Inspect the rendered container flag, ready replicas and expected image digest.
Use a securely provisioned test token; do not print credentials or capture them
in evidence. Verify the RLS report covers every board table with forced policies;
if it does not, require separate read-only catalog evidence and isolation tests.
Authorized canary reads should succeed; unauthorized/cross-tenant access must
not expose data. Check `/dashboard/boards`, ticket details and live SSE updates.

## Immediate, non-destructive rollback

On leakage, duplicate claims, failed policy checks or regressions, halt promotion.
Set `boards.enabled=false` in the affected release's authoritative values and
apply through its normal deployment controller immediately; no schema rollback.
Confirm rollout status and `CODETETHER_BOARDS_ENABLED="false"` on every server
replica (legacy and both colors); disable canary worker polling/automation and
verify board APIs stop accepting work while existing non-board APIs stay healthy.
The flag change requires a pod rollout; it is not instantaneous process control.
Retain migrations 174–180, tickets, task/run links, events and Forgejo artifacts.
Inspect in-flight runs separately: disabling boards does not undo external work.