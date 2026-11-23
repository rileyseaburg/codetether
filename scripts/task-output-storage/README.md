# Native task-output storage checks

These entry points run the real Rust implementation against fresh test-owned
PostgreSQL Docker containers. They no longer extract SQL from Python or connect
to a database supplied through `PGHOST`/`DATABASE_URL`.

Prerequisites: Node, Rust/Cargo, Docker, and the local `postgres:16-alpine` image.
The Rust crate has no third-party dependencies; Cargo runs locked and offline.

```sh
docker pull postgres:16-alpine
TASK_OUTPUT_TEST_DATABASE=1 node scripts/check_task_output_postgres.cjs
TASK_OUTPUT_RECOVERY_DOCKER=1 node scripts/check_task_output_recovery.cjs
```

The storage runner covers full-schema migration reapplication and rollback,
concurrent cursor allocation, run/tenant authorization, terminal-transition lock
ordering, consistent output/status reads, pagination, cursor constraints,
cascade deletion and atomic transcript projection. The recovery runner kills
an isolated PostgreSQL backend while the native append waits inside COMMIT,
then checks crash recovery, committed replay and continued cursor allocation.
It does not simulate host power failure or storage loss.

Both runners retain per-test logs and a JSON result with source hashes under
`artifacts/task-output/`. Set `TASK_OUTPUT_REPORT_DIR` to change the output
location. Missing acknowledgement exits 2; a failed, missing or timed-out test
exits 1. Success requires exactly one passing test for each requested name.
Test-owned databases are cleaned up; old scripts' preserved schemas/containers
are no longer produced. Evidence is local/native, not deployed-system proof.

HTTP/SSE and OPA integration remain covered by the separate
`native_conversation_reads_and_writes_recheck_tenant_ownership` integration test.
