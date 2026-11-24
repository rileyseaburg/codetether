# Row-level security diagnostics

Inspect the database with the native operator command:

```sh
cargo run --manifest-path rust-api/Cargo.toml --locked --offline \
  --bin codetether-db-diagnostics -- --rls-status
```

It reads `DATABASE_URL` or `A2A_DATABASE_URL` and uses the native local PostgreSQL
transport (Unix socket or loopback TCP). It does not migrate or modify the
schema. Results come from one read-only snapshot with a statement timeout.

The JSON report contains `database_available`, `enabled`, and `tables` for
`workers`, `workspaces`, `tasks`, `sessions`, and `rbac_user_roles`. Each table
has `exists`, `rls_enabled`, `rls_forced`, and `policy_count`. Missing tables
remain visible with false flags and zero policies. Overall `enabled` requires
all five tables to exist with RLS enabled. Connection/query failures exit
nonzero rather than returning a successful empty inventory.

This inventories catalog state; it is not an isolation test. In particular,
RLS flags do not prove policy correctness or that a database role cannot bypass
RLS. Native API tenant and authorization checks still apply separately.

The unused Python `rls.py` module and its audit/validation decorators have been
retired. Existing `rls_audit_log` data and the SQL `log_rls_access` function are
preserved where installed. This removal does not add automatic audit events.
The explicit administrative SQL in `rust-api/migrations/enable_rls.sql` and
`disable_rls.sql` remains outside automatic numbered migrations.

Remaining Python workflows use `database.tenant_scope` and `admin_scope`;
`run_server.py` still uses `db_enable_rls` and `init_rls_config` for its legacy
startup option. Those active helpers remain until their callers migrate.

Explicit enablement now runs through Rust:

```sh
cargo run --manifest-path rust-api/Cargo.toml --locked --offline \
  --bin codetether-migrate -- --enable-rls --json
```

This first applies pending numbered migrations, then applies the retained
`enable_rls.sql` policy in one transaction under the schema advisory lock.
Failure rolls back the enablement transaction; earlier numbered migrations
remain committed. A commit transport failure reports an unknown outcome and
is not automatically retried. Enablement remains opt-in and preserves the
legacy policy semantics, including null-tenant allowances and administrator
bypass. The legacy `run_server.py --enable-rls` flag delegates to this command;
a failed requested enablement now stops startup.
