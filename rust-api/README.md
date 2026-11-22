# Rust control-plane migration

This is the standard-library-only replacement under construction for the
Python control plane. It is not a runnable API server yet. The separate
`codetether-agent` repository remains the agent/worker runtime.

No third-party dependencies are used. `cargo tree` should show only this package.

```sh
cargo test --manifest-path rust-api/Cargo.toml
cargo clippy --manifest-path rust-api/Cargo.toml --all-targets -- -D warnings
```

Implemented foundations:

- Bounded JSON decoding with exact numbers, Unicode escape handling, duplicate
  key rejection, and errors that do not echo request data.
- JSON encoding with deterministic object key ordering.
- The current Python API's task-state names, legacy `pending` alias, terminal
  classification, and transition matrix.
- A2A error registry, detailed JSON-RPC error envelopes, REST problem details,
  and plain REST errors, checked against 405 captured Python formatter cases.
- Root JSON-RPC request validation and response envelopes, checked against 52
  captured Python model cases. This preserves existing field omission and
  integer-ID coercion separately from the detailed A2A error format.

Python consumers have not been switched. These implementations do not yet prove
end-to-end API parity. In particular, JSON duplicate-key rejection is deliberately
stricter than Python's default decoder and must be covered in API contract tests.
The error constructors that build domain-specific messages, exception conversion,
and root request dispatch remain to be migrated. Problem timestamps are currently
explicit formatter inputs; the production clock adapter remains to be wired.

See [migration scope](../docs/rust-api-consolidation.md) for the remaining work
and unresolved system-library/service boundary.
