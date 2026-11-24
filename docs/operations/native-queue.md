# Native task queue

The Rust API owns queue admission, run claims, lease renewal, completion,
cancellation and recovery. The Python database pool no longer constructs a
`TaskQueue` singleton. Queue data remains in the existing `tasks` and `task_runs`
tables; removing the Python wrapper does not delete queued work.

Use the existing authenticated interfaces:

| Interface | Scope |
| --- | --- |
| `GET /v1/queue/runs` | Runs belonging to the authenticated user and tenant |
| `GET /v1/queue/runs/{id}` | One run with the same ownership checks |
| MCP `list_task_runs` | The same user/tenant-scoped run listing |
| MCP `get_queue_stats` | Global queue statistics, requiring administrator access |

Run listings and detail now include `model_ref`, `target_agent_name`,
`required_capabilities`, `deadline_at`, `routing_failed_at`, and
`routing_failure_reason`. Unset database values remain JSON null. These fields
describe persisted routing; they do not grant worker execution authority.
The MCP listing continues to omit notification email addresses.

Worker pending-task discovery and extended claims order eligible work by
descending priority, then newest task creation time. Set
`CODETETHER_TASK_CLAIM_ORDER=oldest` on the Rust API to use oldest-first within
each priority instead. The setting ignores surrounding whitespace and case;
unset, empty, or unrecognized values retain newest-first. Task IDs break ties
deterministically. Null priorities and timestamps sort last. This affects queue
selection, not run-history display, and does not bypass eligibility or claim
authorization checks.

The native runtime regression suite exercises authenticated queue listing and
detail, routing projections, cross-user/tenant exclusions, invalid parameters,
and queue statistics, alongside claim, lease and completion behavior:

```sh
cargo test --manifest-path rust-api/Cargo.toml --locked --offline \
  --test postgres_wire native_runtime_over_tcp_rechecks_tenant_ownership \
  -- --ignored --nocapture
```

It requires Docker and a local `postgres:16-alpine` image and uses disposable
databases. Its synthetic identities and policy service do not establish that a
deployed Keycloak/SPIFFE configuration is working.
