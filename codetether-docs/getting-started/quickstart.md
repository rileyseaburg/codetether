---
title: Quick Start
description: Build the Rust API and submit an authorized A2A task
---

# Quick Start

Complete [installation and identity configuration](installation.md) first.
The API requires a configured PostgreSQL database, Keycloak verification keys,
OPA and an authorized workspace with an active worker. It does not execute an
unauthenticated demo task or install through pip.

## Start API and UI

With the web environment configured, run from the repository root:

```bash
make dev
```

Open the network URL printed by startup and sign in through Keycloak. For API-only
startup, use the native executable described in the installation guide.

## Submit an A2A task

Set `CODETETHER_API_TOKEN` to a valid API bearer credential. Replace the workspace
ID and use a fresh message ID for each new task:

```bash
curl --fail-with-body http://127.0.0.1:8001/v1/a2a \
  -H 'Content-Type: application/json' \
  -H 'A2A-Version: 1.0' \
  -H "Authorization: Bearer $CODETETHER_API_TOKEN" \
  -d '{
    "jsonrpc": "2.0",
    "id": "request-1",
    "method": "SendMessage",
    "params": {
      "message": {
        "messageId": "unique-message-1",
        "role": "ROLE_USER",
        "parts": [{"text": "Review this workspace"}]
      },
      "configuration": {"returnImmediately": true},
      "metadata": {"codetetherWorkspaceId": "workspace-id"}
    }
  }'
```

Use the actual API port selected during startup. Success returns an asynchronous
task, not a completed response. Retain its task ID for `GetTask` or subscriptions
and its `contextId` for a follow-up task. A follow-up uses a new `messageId`, the
same workspace and `contextId`, and no `taskId`. Messages addressed to the same
existing task remain unsupported by the native submission path.

## MCP tools

The same API exposes MCP at `/mcp`. Use the
[native MCP messaging guide](https://github.com/rileyseaburg/A2A-Server-MCP/blob/main/docs/agent-messaging-quickstart.md) for tool
discovery, named-agent dispatch and resuming existing worker sessions. MCP
credentials must be accepted for the MCP resource. There is no separate Python
MCP process or implicit global workspace.

See the [Rust API reference](https://github.com/rileyseaburg/A2A-Server-MCP/blob/main/rust-api/README.md) for request contracts,
configuration and remaining migration gaps.
