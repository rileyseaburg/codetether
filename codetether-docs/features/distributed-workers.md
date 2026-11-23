---
title: Distributed Workers
description: Run Rust workers against the native CodeTether API
---

# Distributed Workers

Each Rust worker connects to the API with its own identity and configured
workspaces. The API authorizes task admission and claims against the tenant
and workspace. Notifications announce available work; receiving one does not
grant execution permission.

Use the [agent worker setup](agent-worker.md) for foreground or systemd startup.
The Python polling worker, Python JSON configuration examples and
`make worker-legacy` are removed. Use the separate `codetether-agent/` repository
for worker implementation and configuration.

## Task and session lifecycle

Submit work through native A2A, MCP or the dashboard. A successful asynchronous
submission creates a queued task; it does not mean a worker has finished it.
Track the task state and output through the API. Offline or ineligible workers
can leave tasks pending.

For existing worker sessions, native MCP `send_message_async` requires an
explicit workspace ID and an existing session ID. Native A2A follow-up tasks
use a returned `contextId` instead. These identifiers are not interchangeable.
See the [messaging guide](https://github.com/rileyseaburg/A2A-Server-MCP/blob/main/docs/agent-messaging-quickstart.md)
for examples.

## Moving an old installation

Install a Rust binary, configure server/workspace/credential settings, then
start `codetether-worker.service`. The retained installer checks for and
disables an enabled `a2a-agent-worker` service. It does not import Python worker
configuration or delete installed data. Review old settings explicitly and
avoid running two workers unintentionally against the same workspace.

The [native API reference](https://github.com/rileyseaburg/A2A-Server-MCP/blob/main/rust-api/README.md)
documents current identity and local-gateway requirements as well as remaining
migration gaps. Do not infer end-to-end deployment readiness from successful
worker startup alone.
