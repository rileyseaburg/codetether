# Verify transient retry and session continuity

The Rust control plane owns transient retry policy and applies retry decisions
inside the worker release transaction. `CODETETHER_TRANSIENT_RETRY_MAX_ATTEMPTS`
sets the retry budget (default `3`; `0` disables retries). Permanent provider
errors take precedence over transient text. A retry preserves the selected
agent session and keeps transcript session identity separate.

Run policy and compatibility checks from the repository root:

```sh
cargo test --manifest-path rust-api/Cargo.toml --locked --offline --test transient_retry
```

The suite retains the 220-case historical Python fixture and checks observed
provider errors and continuity across repeated attempts. Python is not needed.

Verify the actual PostgreSQL release transaction using a disposable local
database, with Docker and the `postgres:16-alpine` image already available:

```sh
cargo test --manifest-path rust-api/Cargo.toml --locked --offline \
  --test postgres_wire transient_release_ \
  -- --ignored --nocapture
```

This replaces `scripts/verify_transient_requeue.py` and the retired
`scripts/verify_live_transient_requeue.py`. The Rust check applies
bundled migrations, claims a task, releases a transient failure, and inspects
the committed task/run state. It verifies tenant rejection, duplicate-release
rejection, the 30-second first retry delay, preserved session/repository metadata,
and final failure once the configured budget is exhausted. A second scenario
uses the original live probe's overload and insufficient-balance errors: the
first failure requeues, while the permanent failure remains terminal even with
retry budget left. Both scenarios acquire real leases and verify persisted
error text, terminal run state, and publication counts. Its database is
isolated from deployed application data.

These checks establish policy and transaction behavior. They do not verify a
deployed worker's credentials, HTTP ingress, or provider connectivity.

The retired live probe directly inserted an unscoped running task and reset its
status between calls. It did not acquire a native lease or provide a run ID.
Those assumptions no longer match the native release contract. These checks
use isolated tenant/workspace/worker records and the native claim/release
functions; they never create probe rows in a deployed database.
