# Protocol upgrade targets

Verified against official released specifications on 2026-11-22. These are
migration targets, not claims about current runtime compliance.

| Protocol | Target | Current evidence |
| --- | --- | --- |
| A2A | Specification 1.0.0, wire version `1.0` | Rust API card schema still defaults to `0.3`; agent RPC dispatch inspected uses legacy method names |
| MCP | `2026-07-28` | No complete current-revision MCP endpoint established in the Rust API audit |
| CodeTether worker | Existing task/claim/session contract | Resume task and scoped notification adapters exist; full production wiring remains open |

## A2A upgrade

Use the [released specification](https://a2a-protocol.org/v1.0.0/specification/),
including its migration appendix. Implement current wire models and operations,
version selection, discovery, error handling, task lifecycle and streaming as a
coherent interface. Retain explicit legacy handling while existing clients need
it; do not label a legacy payload as 1.0. Test both versions and unsupported
version responses. The wire version uses major/minor, without the patch number.

A supplied context that cannot be accepted must be rejected rather than replaced.
Map the standard context to authorized durable conversation ownership. Verify
original-session execution, cancellation and result delivery across actual API
and worker processes before claiming continuity. Task IDs and context IDs serve
different purposes and must remain distinct.

## MCP upgrade

Use the [current changelog](https://modelcontextprotocol.io/specification/2026-07-28/changelog)
and [versioning rules](https://modelcontextprotocol.io/specification/2026-07-28/basic/versioning).
Implement per-request protocol/capability metadata, matching HTTP version
handling, discovery, and explicit unsupported-version responses. Current MCP
removes the legacy initialization handshake and protocol session identifier;
legacy support therefore needs a separate, tested compatibility path. Audit
subscriptions, multi-round-trip requests, authorization, and supported tools
against the current schemas. Advertise only implemented capabilities; protocol
sessions must not stand in for CodeTether conversation ownership.

## When to add a CodeTether extension

No new public protocol is justified by session continuation alone: first
implement standard A2A context semantics and the existing worker contract.
If a remaining requirement needs interoperable fields or guarantees unavailable
in those contracts, document the gap and define a versioned extension using the
standard negotiation mechanism. Specify schemas, identity/tenant binding,
errors, replay and retry rules, downgrade behavior, compatibility and executable
producer/consumer tests. Never silently downgrade a required continuity or
security guarantee. Do not advertise an extension before both ends implement it.

## Completion evidence

- Current-version wire fixtures and negative conformance tests.
- Explicit legacy-version tests with no accidental mixing of wire models.
- Interoperability through real agent and API processes, including tenant denial,
  missing context, cancellation, duplicate delivery and uncertain outcomes.
- Discovery accurately describes deployed capabilities and versions.
- Python protocol handlers removed after callers switch to verified Rust paths.
