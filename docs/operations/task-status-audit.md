# Task status audit

Migration `173_task_status_audit_trigger` records each actual change to
`task_runs.status` in `task_status_audit`. The transition and audit row commit
together. If the audit insert fails, the status update fails too. Rewriting the
same status does not add a row; inserting a run does not fabricate a prior
status. Nullable legacy statuses remain representable.

Each new row contains the run ID, old/new status, timestamp, database role,
and task/tenant/lease-owner context. The database role in `actor` identifies the
database writer, not a verified human identity. A lease owner is context and
does not prove who requested cancellation or recovery. Raw prompts, provider
errors and credentials are not copied into new audit metadata.

Existing audit rows are retained. The existing foreign key still deletes a
run's audit history when that run is deleted. No historical transitions are
reconstructed from current status.

Rust callers use `postgres::task_status_audit::history` with the authenticated
tenant, run ID, limit (1–200), and an authorization callback for the owning task.
The reader checks both run and task tenancy and holds shared row locks while
authorization is checked before and after reading. Results are ordered newest
first, using the audit ID to resolve equal timestamps. Access and database
failures return errors rather than an apparently empty history. This is an
internal repository interface; it does not add an HTTP endpoint.

Verify using Docker and a locally available `postgres:16-alpine` image:

```sh
cargo test --manifest-path rust-api/Cargo.toml --locked --offline \
  --test postgres_wire task_status_audit_is_atomic_and_tenant_scoped \
  -- --ignored --nocapture
```

The test applies bundled migrations in an isolated database and checks commit,
rollback, audit-write failure, authorization, ordering, nullable states, migration
replay and deletion behavior.
