# Native agent messaging

CodeTether routes execution through the Rust API and authorized workers.
Python `EnhancedAgent` subclasses, the process-local registry and its demo
servers have been removed.

## Call the existing MCP protocol

Start the native API using the [Rust setup guide](../rust-api/README.md).
Configure `CODETETHER_API_ADDR` as its loopback socket address (for example
`127.0.0.1:8001`) and `CODETETHER_API_TOKEN` as a valid bearer credential
accepted by the MCP resource. The example client only connects to loopback;
use a configured local gateway when accessing a remote deployment.

Discover available tools:

```bash
cargo run --manifest-path rust-api/Cargo.toml --locked --offline --example mcp_tools -- list
```

Submit work to a named agent in a workspace your identity can access. Replace
the example agent name and workspace ID with your configured values:

```bash
cargo run --manifest-path rust-api/Cargo.toml --locked --offline --example mcp_tools -- \
  call send_to_agent '{"agent_name":"reviewer","codebase_id":"workspace-id","message":"Review the pending change"}'
```

This creates a task; it does not mean the agent has completed the work. An
offline recipient may remain pending. Use the returned task ID with the task
operations advertised by tool discovery. A worker must be eligible to claim
the task, and registration alone is not authorization.

To resume an existing native worker session:

```bash
cargo run --manifest-path rust-api/Cargo.toml --locked --offline --example mcp_tools -- \
  call send_message_async '{"codebase_id":"workspace-id","conversation_id":"session-id","message":"Continue with the tests"}'
cargo run --manifest-path rust-api/Cargo.toml --locked --offline --example mcp_tools -- \
  call get_messages '{"codebase_id":"workspace-id","conversation_id":"session-id","limit":50}'
```

The session ID must already exist in that workspace. These MCP session IDs
are distinct from A2A `contextId` values. For a new A2A conversation, use the
[documented SendMessage contract](../rust-api/README.md) and retain its returned
context ID for subsequent tasks.

Failures may report a committed prompt or an uncertain dispatch outcome.
Reconcile the returned task before retrying a write. There is no global
in-memory message feed or implicit default workspace.
