# Agent messaging implementation

The Python enhanced-agent implementation and its broadcast acknowledgments
have been retired. The current execution boundary is the native Rust API,
with tenant/workspace authorization, persistent task admission, worker
claims and persisted session history.

- [Messaging quickstart](agent-messaging-quickstart.md) uses the existing MCP client.
- [Rust API reference](../rust-api/README.md) describes named-agent routing,
  session resume, discovery, A2A contexts and failure semantics.
- [Migration record](rust-api-consolidation.md) tracks remaining Python work.

Process-local Python event subscriptions and `EnhancedAgent` subclasses are
not compatibility APIs. The removed demo servers, their in-memory registries,
and the old Cypress launcher should not be used as deployment examples.
